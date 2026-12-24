//! What a catalog looks like once things have other names.

use std::collections::{HashMap, HashSet};

use super::{Dialect as _, SqliteDialect, objects, scratch::Scratch, text};
use crate::{
    catalog::*,
    ddl::Renames,
    dialect::{TokenKind, tokens},
    sqlite::{
        definition::{IndexText, created},
        dialect::{RULES, unquoted},
    },
};

/// What is renamed in one schema, all by their old names.
#[derive(Default)]
pub struct Own {
    pub tables: Vec<(String, String)>,
    pub columns: Vec<(String, String, String)>,
}

impl Own {
    pub fn new(renames: &Renames, schema: &str) -> Self {
        let tables = renames.objects.iter().filter(|(object, _)| {
            object.name.schema == schema && matches!(object.kind, ObjectKind::Relation(_))
        });
        let columns = renames
            .columns
            .iter()
            .filter(|(table, ..)| table.schema == schema);
        Self {
            tables: tables
                .map(|(object, new)| (object.name.name.clone(), new.name.clone()))
                .filter(|(old, new)| old != new)
                .collect(),
            columns: columns
                .map(|(table, old, new)| (table.name.clone(), old.clone(), new.clone()))
                .filter(|(_, old, new)| old != new)
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tables.is_empty() && self.columns.is_empty()
    }

    /// The statements for it, in an order in which no name is taken yet. Only
    /// for what there is.
    pub fn statements(&self, schema: &Schema) -> Vec<(ObjectRef, String)> {
        let mut steps = Vec::new();
        let mut by_table: HashMap<&str, Vec<(String, String)>> = HashMap::new();
        for (table, old, new) in &self.columns {
            by_table
                .entry(table)
                .or_default()
                .push((old.clone(), new.clone()));
        }
        for relation in schema
            .relations
            .iter()
            .filter(|r| r.kind == RelationKind::Table)
        {
            let Some(pairs) = by_table.remove(relation.name.as_str()) else {
                continue;
            };
            let known: Vec<String> = relation.columns.iter().map(|c| c.name.clone()).collect();
            let table = ObjectName::new(schema.name.clone(), relation.name.clone());
            let object = ObjectRef::new(ObjectKind::Relation(relation.kind), table);
            let name = objects::name(&schema.name, &relation.name);
            for (old, new) in in_order(pairs, known) {
                let sql = format!(
                    "ALTER TABLE {name} RENAME COLUMN {} TO {}",
                    SqliteDialect.identifier(&old),
                    SqliteDialect.identifier(&new)
                );
                steps.push((object.clone().with_detail(old), sql));
            }
        }
        let tables = schema
            .relations
            .iter()
            .filter(|r| r.kind == RelationKind::Table);
        let is_table = |name: &String| {
            schema
                .relation(name)
                .is_some_and(|r| r.kind == RelationKind::Table)
        };
        let pairs = self
            .tables
            .iter()
            .filter(|(old, _)| is_table(old))
            .cloned()
            .collect();
        let known = schema
            .relations
            .iter()
            .map(|relation| relation.name.clone())
            .collect();
        drop(tables);
        for (old, new) in in_order(pairs, known) {
            let sql = format!(
                "ALTER TABLE {} RENAME TO {}",
                objects::name(&schema.name, &old),
                SqliteDialect.identifier(&new)
            );
            let table = ObjectName::new(schema.name.clone(), old);
            let object = ObjectRef::new(ObjectKind::Relation(RelationKind::Table), table);
            steps.push((object, sql));
        }
        steps
    }
}

/// Two that swap their names need a third one in between.
fn in_order(mut pairs: Vec<(String, String)>, mut known: Vec<String>) -> Vec<(String, String)> {
    let mut steps = Vec::new();
    pairs.retain(|(old, _)| known.contains(old));
    while !pairs.is_empty() {
        let is_free = |(old, new): &(String, String)| {
            let mut others = known.iter().filter(|name| *name != old);
            !others.any(|name| name.eq_ignore_ascii_case(new))
        };
        let (old, new) = match pairs.iter().position(is_free) {
            Some(ix) => pairs.remove(ix),
            None => {
                let mut number = 1;
                let taken = |name: &String| {
                    let wanted = pairs.iter().map(|(_, new)| new);
                    known
                        .iter()
                        .chain(wanted)
                        .any(|other| other.eq_ignore_ascii_case(name))
                };
                let between = loop {
                    let name = format!("otterbase_{number}");
                    if !taken(&name) {
                        break name;
                    }
                    number += 1;
                };
                // Taken by something that keeps its name: SQLite says so.
                let is_stuck = !pairs
                    .iter()
                    .any(|(old, _)| pairs.iter().any(|(_, new)| new.eq_ignore_ascii_case(old)));
                if is_stuck {
                    pairs.remove(0)
                } else {
                    let (old, _) = pairs[0].clone();
                    pairs[0].0.clone_from(&between);
                    (old, between)
                }
            }
        };
        known.retain(|name| *name != old);
        known.push(new.clone());
        steps.push((old, new));
    }
    steps
}

/// The names of columns and tables that change, in lower case.
type Pairs = HashMap<String, String>;

fn pairs<'a>(all: impl Iterator<Item = (&'a String, &'a String)>) -> Pairs {
    all.map(|(old, new)| (old.to_ascii_lowercase(), new.clone()))
        .collect()
}

/// SQL with other names in it.
fn replaced(sql: &str, names: &Pairs) -> String {
    if names.is_empty() {
        return sql.to_owned();
    }
    let all: Vec<_> = tokens(sql, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let (mut result, mut at) = (String::new(), 0);
    for (ix, token) in all.iter().enumerate() {
        if !matches!(token.kind, TokenKind::Word | TokenKind::QuotedIdentifier) {
            continue;
        }
        let text = |ix: usize| all.get(ix).map_or("", |token| &sql[token.range.clone()]);
        let own = text(ix);
        let is_word = token.kind == TokenKind::Word;
        let is_other = is_word && text(ix + 1) == "("
            || ix > 0 && text(ix - 1).eq_ignore_ascii_case("collate");
        let Some(new) = names
            .get(&unquoted(own).to_ascii_lowercase())
            .filter(|_| !is_other)
        else {
            continue;
        };
        result.push_str(&sql[at..token.range.start]);
        result.push_str(&SqliteDialect.identifier(new));
        at = token.range.end;
    }
    result.push_str(&sql[at..]);
    result
}

/// The same, but only what stands in the first parentheses if the text is that
/// of a key or a check.
fn replaced_in_constraint(sql: &str, names: &Pairs) -> String {
    let start = sql.trim_start().to_ascii_lowercase();
    let words = ["primary key", "unique", "check", "foreign key"];
    match sql
        .find('(')
        .filter(|_| words.iter().any(|word| start.starts_with(word)))
    {
        Some(open) => {
            let close = sql.rfind(')').map_or(sql.len(), |close| close + 1);
            let inner = replaced(&sql[open..close.max(open)], names);
            format!("{}{inner}{}", &sql[..open], &sql[close.max(open)..])
        }
        None => replaced(sql, names),
    }
}

pub fn rename(catalog: &Catalog, renames: &Renames) -> Catalog {
    let mut result = catalog.clone();
    for schema in &mut result.schemas {
        let own = Own::new(renames, &schema.name);
        if own.is_empty() {
            continue;
        }
        let mut new = (**schema).clone();
        rename_schema(&mut new, &own);
        follow(&mut new, schema, &own);
        *schema = new.into();
    }
    let schemas = renames.objects.iter();
    let schemas = schemas.filter(|(object, _)| object.kind == ObjectKind::Schema);
    let schemas: Vec<_> = schemas
        .map(|(object, new)| (object.name.schema.as_str(), new.schema.as_str()))
        .collect();
    for schema in &mut result.schemas {
        if let Some((_, new)) = schemas.iter().find(|(old, _)| *old == schema.name) {
            move_schema(std::sync::Arc::make_mut(schema), new);
        }
    }
    result
}

/// The same schema as another database. Files don't know what they are called,
/// so only views and triggers may name it. Without the name, they mean their
/// own file wherever that is attached.
fn move_schema(schema: &mut Schema, new: &str) {
    let old = std::mem::replace(&mut schema.name, new.to_owned());
    let names = schema.relations.iter();
    let names: HashSet<_> = names
        .map(|relation| relation.name.to_ascii_lowercase())
        .collect();
    let respell = |sql: &mut String| *sql = unqualified(sql, &old, &names);
    let follow = |schema: &mut String| {
        if *schema == old {
            new.clone_into(schema);
        }
    };
    for relation in &mut schema.relations {
        for key in &mut relation.foreign_keys {
            follow(&mut key.references.schema);
        }
        for object in &mut relation.depends_on {
            follow(&mut object.name.schema);
        }
        if relation.kind == RelationKind::View {
            let texts = [&mut relation.definition, &mut relation.source];
            texts.into_iter().flatten().for_each(respell);
        }
        for trigger in &mut relation.triggers {
            respell(&mut trigger.definition);
        }
    }
}

/// Writes `table` for `schema.table`. Something else can be called like the
/// schema, but it has no tables.
fn unqualified(sql: &str, schema: &str, tables: &HashSet<String>) -> String {
    let all: Vec<_> = tokens(sql, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let text = |ix: usize| all.get(ix).map_or("", |token| &sql[token.range.clone()]);
    let (mut result, mut at) = (String::new(), 0);
    for (ix, token) in all.iter().enumerate() {
        let is_it = unquoted(text(ix)).eq_ignore_ascii_case(schema)
            && text(ix + 1) == "."
            && (ix == 0 || text(ix - 1) != ".")
            && tables.contains(&unquoted(text(ix + 2)).to_ascii_lowercase());
        if is_it {
            result.push_str(&sql[at..token.range.start]);
            at = all[ix + 2].range.start;
        }
    }
    result + &sql[at..]
}

/// Takes over the definitions as SQLite itself writes them, where it can be
/// asked.
fn follow(new: &mut Schema, old: &Schema, own: &Own) {
    let is_known = |relation: &Relation| relation.source.is_some() || relation.extension.is_some();
    if !old.relations.iter().all(is_known) {
        return;
    }
    let Some(scratch) = Scratch::new(old) else {
        return;
    };
    // Columns that are only planned aren't in the definition yet.
    let real = scratch.read();
    let Some(real) = real else {
        return;
    };
    for (_, sql) in own.statements(&real) {
        if scratch.run(&sql).is_err() {
            return;
        }
    }
    let Some(now) = scratch.read() else {
        return;
    };
    for relation in new.relations.iter_mut().filter(|r| r.extension.is_none()) {
        let Some(now) = now.relation(&relation.name) else {
            continue;
        };
        relation.source.clone_from(&now.source);
        if relation.kind == RelationKind::View {
            relation.definition.clone_from(&now.definition);
        }
        for index in relation
            .indexes
            .iter_mut()
            .filter(|index| !index.constraint)
        {
            if let Some(now) = now.indexes.iter().find(|other| other.name == index.name) {
                index.definition.clone_from(&now.definition);
            }
        }
        for trigger in &mut relation.triggers {
            if let Some(now) = now.triggers.iter().find(|other| other.name == trigger.name) {
                trigger.definition.clone_from(&now.definition);
            }
        }
    }
}

fn rename_schema(schema: &mut Schema, own: &Own) {
    let tables = pairs(own.tables.iter().map(|(old, new)| (old, new)));
    let of = |table: &str| {
        let own = own
            .columns
            .iter()
            .filter(|(name, ..)| name.eq_ignore_ascii_case(table));
        pairs(own.map(|(_, old, new)| (old, new)))
    };
    let all = |sql: &str, names: &std::collections::BTreeSet<String>| {
        // Whatever mentions a table can mean its columns.
        let mut pairs = tables.clone();
        for (table, old, new) in &own.columns {
            if names.contains(&table.to_ascii_lowercase()) {
                pairs.insert(old.to_ascii_lowercase(), new.clone());
            }
        }
        replaced(sql, &pairs)
    };
    let everywhere = |sql: &str, table: &str| {
        let mut names = crate::sqlite::introspect::names(sql);
        names.insert(table.to_ascii_lowercase());
        all(sql, &names)
    };
    for relation in &mut schema.relations {
        let old = relation.name.clone();
        let columns = of(&old);
        rename_columns(relation, &columns);
        for key in &mut relation.foreign_keys {
            let there = of(&key.references.name);
            for name in &mut key.referenced_columns {
                if let Some(new) = there.get(&name.to_ascii_lowercase()) {
                    name.clone_from(new);
                }
            }
            if let Some(new) = tables.get(&key.references.name.to_ascii_lowercase()) {
                key.references.name.clone_from(new);
            }
            key.definition = text::foreign_key(key);
        }
        if relation.kind == RelationKind::View {
            for sql in [&mut relation.definition, &mut relation.source]
                .into_iter()
                .flatten()
            {
                *sql = everywhere(sql, &old);
            }
        }
        for trigger in &mut relation.triggers {
            // Its own name isn't that of a table.
            let start = created(&trigger.definition).map_or(0, |created| created.range.end);
            let rest = everywhere(&trigger.definition[start..], &old);
            trigger.definition.replace_range(start.., &rest);
        }
        for object in &mut relation.depends_on {
            if let Some(new) = tables.get(&object.name.name.to_ascii_lowercase()) {
                object.name.name.clone_from(new);
            }
        }
        if let Some(new) = tables.get(&old.to_ascii_lowercase()) {
            relation.name.clone_from(new);
            requalify(relation, &old, new);
            for index in relation
                .indexes
                .iter_mut()
                .filter(|index| !index.constraint)
            {
                if let Some(text) = IndexText::read(&index.definition) {
                    let name = SqliteDialect.identifier(new);
                    index.definition.replace_range(text.table, &name);
                }
            }
        }
    }
    schema.relations.sort_by(|a, b| a.name.cmp(&b.name));
}

/// `old.column` in the definition of the table itself.
fn requalify(relation: &mut Relation, old: &str, new: &str) {
    let change = |sql: &mut String| {
        let all: Vec<_> = tokens(sql, &RULES)
            .filter(|token| token.kind != TokenKind::Comment)
            .collect();
        let pairs = all.windows(2).filter(|pair| {
            matches!(pair[0].kind, TokenKind::Word | TokenKind::QuotedIdentifier)
                && &sql[pair[1].range.clone()] == "."
                && unquoted(&sql[pair[0].range.clone()]).eq_ignore_ascii_case(old)
        });
        let ranges: Vec<_> = pairs.map(|pair| pair[0].range.clone()).collect();
        for range in ranges.into_iter().rev() {
            sql.replace_range(range, &SqliteDialect.identifier(new));
        }
    };
    for column in &mut relation.columns {
        if let Generated::Stored(sql) | Generated::Virtual(sql) = &mut column.generated {
            change(sql);
        }
    }
    for constraint in &mut relation.constraints {
        change(&mut constraint.definition);
    }
    for index in relation
        .indexes
        .iter_mut()
        .filter(|index| !index.constraint)
    {
        index
            .keys
            .iter_mut()
            .for_each(|key| change(&mut key.expression));
        index.predicate.iter_mut().for_each(change);
    }
}

fn rename_columns(relation: &mut Relation, columns: &Pairs) {
    if columns.is_empty() {
        return;
    }
    let rename = |name: &mut String| {
        if let Some(new) = columns.get(&name.to_ascii_lowercase()) {
            name.clone_from(new);
        }
    };
    for column in &mut relation.columns {
        rename(&mut column.name);
        if let Generated::Stored(sql) | Generated::Virtual(sql) = &mut column.generated {
            *sql = replaced(sql, columns);
        }
    }
    for constraint in &mut relation.constraints {
        constraint.columns.iter_mut().for_each(rename);
        constraint.definition = replaced_in_constraint(&constraint.definition, columns);
    }
    for key in &mut relation.foreign_keys {
        key.columns.iter_mut().for_each(rename);
    }
    for index in &mut relation.indexes {
        index.columns.iter_mut().flatten().for_each(rename);
        for key in &mut index.keys {
            key.expression = replaced(&key.expression, columns);
        }
        if let Some(predicate) = &mut index.predicate {
            *predicate = replaced(predicate, columns);
        }
        if let Some(text) = IndexText::read(&index.definition) {
            let rest = replaced(&index.definition[text.table.end..], columns);
            index.definition.replace_range(text.table.end.., &rest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_can_swap() {
        let own = |pairs: &[(&str, &str)]| {
            let pairs = pairs
                .iter()
                .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()));
            in_order(pairs.collect(), vec!["a".into(), "b".into(), "c".into()])
        };
        let to = |steps: Vec<(String, String)>| {
            let steps = steps.iter().map(|(a, b)| format!("{a}>{b}"));
            steps.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(
            to(own(&[("a", "b"), ("b", "c"), ("c", "d")])),
            "c>d b>c a>b"
        );
        assert_eq!(
            to(own(&[("a", "b"), ("b", "a")])),
            "a>otterbase_1 b>a otterbase_1>b"
        );
        assert_eq!(to(own(&[("a", "A")])), "a>A");
        // Taken, which only SQLite can refuse.
        assert_eq!(to(own(&[("a", "b")])), "a>b");
    }

    #[test]
    fn only_names_are_replaced() {
        let names = pairs([(&"key".to_owned(), &"No 1".to_owned())].into_iter());
        assert_eq!(
            replaced("key > 'key' and \"KEY\" = key(1) -- key", &names),
            "\"No 1\" > 'key' and \"No 1\" = key(1) -- key"
        );
        assert_eq!(
            replaced_in_constraint("PRIMARY KEY (key, b)", &names),
            "PRIMARY KEY (\"No 1\", b)"
        );
    }

    #[test]
    fn a_view_forgets_the_name_of_its_file() {
        let tables = HashSet::from(["t".to_owned(), "main".to_owned()]);
        for (sql, wanted) in [
            ("select main.t.a from main . \"T\"", "select t.a from \"T\""),
            (
                "select main.a from \"main\".main",
                "select main.a from main",
            ),
            ("select 'main.t', x.main.t", "select 'main.t', x.main.t"),
        ] {
            assert_eq!(unqualified(sql, "main", &tables), wanted);
        }
    }
}
