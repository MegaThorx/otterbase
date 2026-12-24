//! Catalogs after something has another name, with the texts that name it.
//! Two things need this: what somebody wants after a rename, where every text
//! goes along, and what the server makes of it, which leaves out some.

use std::{collections::HashMap, ops::Range, sync::Arc};

use super::{bare, parts, qualified, quoted};
use crate::{
    catalog::*,
    ddl::Renames,
    dialect::{Token, TokenKind, tokens},
    mysql::dialect::{MySqlDialect, RULES},
    sql::analysis::{Origin, ReferenceKind, Resolver, SourceKind, analyze},
};

/// How far a rename goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Into every text that is known to mean it.
    All,
    /// As far as the server takes care by itself: not into views, nor the
    /// bodies of triggers, nor defaults that ask a sequence.
    Server,
}

/// Knows the new name of everything.
#[derive(Default)]
pub struct Names {
    /// Tables, views, and sequences, which can't share a name.
    relations: HashMap<ObjectName, ObjectName>,
    routines: HashMap<(bool, ObjectName), ObjectName>,
    events: HashMap<ObjectName, ObjectName>,
    /// By the old name of the table and the old name in lower case.
    columns: HashMap<ObjectName, HashMap<String, String>>,
    is_maria: bool,
}

type Edits = Vec<(Range<usize>, String)>;

/// The number of a name such as `orders_ibfk_1`, which the server made up.
fn numbered<'a>(name: &'a str, table: &str, label: &str) -> Option<&'a str> {
    let number = name.strip_prefix(table)?.strip_prefix(label)?;
    let is_number = !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit());
    is_number.then_some(number)
}

fn apply(sql: &str, mut edits: Edits) -> String {
    edits.sort_by_key(|(range, _)| range.start);
    edits.dedup_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(sql.len());
    let mut done = 0;
    for (range, new) in edits {
        out.push_str(&sql[done..range.start]);
        out.push_str(&new);
        done = range.end;
    }
    out.push_str(&sql[done..]);
    out
}

/// Whether a token can be a name. With `ANSI_QUOTES`, one in double quotes is.
fn is_name(token: &Token, text: &str) -> bool {
    match token.kind {
        TokenKind::Word => true,
        TokenKind::QuotedIdentifier => !text.starts_with('"'),
        _ => false,
    }
}

impl Names {
    pub fn new(renames: &Renames, is_maria: bool) -> Self {
        let mut names = Self {
            is_maria,
            ..Self::default()
        };
        for (object, new) in &renames.objects {
            let (old, new) = (object.name.clone(), new.clone());
            match object.kind {
                ObjectKind::Routine(kind) => {
                    let is_procedure = kind == RoutineKind::Procedure;
                    names.routines.insert((is_procedure, old), new);
                }
                ObjectKind::Event => _ = names.events.insert(old, new),
                // A database can't get another name.
                ObjectKind::Schema => {}
                _ => _ = names.relations.insert(old, new),
            }
        }
        for (table, old, new) in &renames.columns {
            let columns = names.columns.entry(table.clone()).or_default();
            columns.insert(old.to_lowercase(), new.clone());
        }
        names
    }

    fn is_empty(&self) -> bool {
        self.relations.is_empty()
            && self.routines.is_empty()
            && self.events.is_empty()
            && self.columns.is_empty()
    }

    pub fn relation(&self, name: &ObjectName) -> ObjectName {
        self.relations.get(name).unwrap_or(name).clone()
    }

    pub fn column(&self, table: &ObjectName, column: &str) -> String {
        let columns = self.columns.get(table);
        let new = columns.and_then(|columns| columns.get(&column.to_lowercase()));
        new.map_or_else(|| column.to_owned(), Clone::clone)
    }

    /// Whether SQL about a table names a column that has another name now.
    pub fn touches(&self, table: &ObjectName, sql: &str) -> bool {
        self.columns.contains_key(table) && !self.own_edits(sql, table, false).is_empty()
    }

    /// The columns of a table in SQL about it, where every name that stands
    /// alone is one. In an index, a length can follow the name.
    fn own_edits(&self, sql: &str, table: &ObjectName, has_lengths: bool) -> Edits {
        let Some(columns) = self.columns.get(table) else {
            return Edits::new();
        };
        let tokens: Vec<Token> = tokens(sql, &RULES)
            .filter(|token| token.kind != TokenKind::Comment)
            .collect();
        let text = |ix: usize| tokens.get(ix).map_or("", |token| &sql[token.range.clone()]);
        let mut edits = Edits::new();
        for (ix, token) in tokens.iter().enumerate() {
            if !is_name(token, text(ix)) {
                continue;
            }
            let calls = text(ix + 1) == "(" && !(has_lengths && text(ix).starts_with('`'));
            let before = ix.checked_sub(1).map_or("", text);
            // `partition a values …`, `collate a`, `convert(… using a)`
            let is_other = before == "."
                || ["partition", "subpartition", "collate", "using", "set"]
                    .iter()
                    .any(|word| before.eq_ignore_ascii_case(word));
            if calls || is_other || text(ix + 1) == "." {
                continue;
            }
            if let Some(new) = columns.get(&bare(text(ix)).to_lowercase()) {
                edits.push((token.range.clone(), quoted(new)));
            }
        }
        edits
    }

    fn own(&self, sql: &str, table: &ObjectName) -> String {
        apply(sql, self.own_edits(sql, table, false))
    }

    /// Names with a schema, as the server writes them in what it keeps.
    fn qualified_edits(&self, sql: &str, skip: &[usize]) -> Edits {
        let tokens: Vec<Token> = tokens(sql, &RULES)
            .filter(|token| token.kind != TokenKind::Comment)
            .collect();
        let text = |ix: usize| tokens.get(ix).map_or("", |token| &sql[token.range.clone()]);
        let mut edits = Edits::new();
        let mut at = 0;
        while at + 2 < tokens.len() {
            let is_path = is_name(&tokens[at], text(at))
                && text(at + 1) == "."
                && is_name(&tokens[at + 2], text(at + 2));
            if !is_path {
                at += 1;
                continue;
            }
            let old = ObjectName::new(bare(text(at)), bare(text(at + 2)));
            let new = match text(at + 3) {
                "(" => self.routines.get(&(false, old)),
                _ => self.relations.get(&old),
            };
            if let Some(new) = new
                && !skip.contains(&tokens[at].range.start)
            {
                let range = tokens[at].range.start..tokens[at + 2].range.end;
                edits.push((range, qualified(new)));
            }
            at += 3;
            // A column behind it
            while text(at) == "." {
                at += 2;
            }
        }
        edits
    }

    /// The query of a view, as the server writes it.
    fn query(&self, sql: &str, schema: &str, old: &Catalog) -> String {
        let analysis = analyze(sql, 0..sql.len(), &MySqlDialect);
        let search_path = [schema.to_owned()];
        let resolver = Resolver {
            analysis: &analysis,
            catalog: old,
            search_path: &search_path,
        };
        let mut edits = Edits::new();
        let mut columns = Vec::new();
        for reference in &analysis.references {
            if reference.kind != ReferenceKind::Column {
                continue;
            }
            // `alias`.`column` looks like a table in a schema.
            if let [qualifier, _] = reference.path.as_slice() {
                columns.push(qualifier.range.start);
            }
            let Some((source, column)) = resolver.column(reference.scope, &reference.path) else {
                continue;
            };
            // Without an alias, a table goes by its own name.
            if let (SourceKind::Table(path), None, [qualifier, _]) =
                (&source.kind, &source.alias, reference.path.as_slice())
                && let Some(name) = path.last()
            {
                let at = match path.as_slice() {
                    [schema, _] => &schema.text,
                    _ => schema,
                };
                let was = ObjectName::new(at, name.text.clone());
                let new = self.relation(&was);
                if new.name != was.name {
                    edits.push((qualifier.range.clone(), quoted(&new.name)));
                }
            }
            let (Origin::Table(table, column), Some(last)) =
                (&column.origin, reference.path.last())
            else {
                continue;
            };
            let new = self.column(table, column);
            // Behind an alias of its own, the name is the same as ever.
            if new != *column && last.text.eq_ignore_ascii_case(column) {
                edits.push((last.range.clone(), quoted(&new)));
            }
        }
        edits.extend(self.qualified_edits(sql, &columns));
        apply(sql, edits)
    }

    /// The first words of a trigger, and what it says about its own row.
    fn trigger(&self, sql: &str, table: &ObjectName, reach: Reach) -> String {
        let Some(header) = parts::header(sql) else {
            return sql.to_owned();
        };
        let mut edits = Edits::new();
        let new = self.relation(table);
        if new != *table
            && let Some((_, range)) = &header.table
        {
            edits.push((range.clone(), qualified(&new)));
            if new.schema != table.schema {
                let name = ObjectName::new(new.schema.clone(), header.name.name.clone());
                edits.push((header.name_range.clone(), qualified(&name)));
            }
        }
        if let (Reach::All, Some(columns)) = (reach, self.columns.get(table)) {
            for (range, name) in row_columns(sql) {
                if let Some(new) = columns.get(&name) {
                    edits.push((range, quoted(new)));
                }
            }
        }
        apply(sql, edits)
    }

    fn table(&self, name: &ObjectName, table: &Relation, reach: Reach) -> Relation {
        let mut new = table.clone();
        let new_name = self.relation(name);
        new.name.clone_from(&new_name.name);
        let own = |sql: &str| self.own(sql, name);
        let columns = |names: &[String]| -> Vec<String> {
            let names = names.iter().map(|column| self.column(name, column));
            names.collect()
        };
        for column in &mut new.columns {
            column.name = self.column(name, &column.name);
            if let Some(default) = &mut column.default {
                *default = own(default);
                if reach == Reach::All {
                    *default = apply(default, self.qualified_edits(default, &[]));
                }
            }
            column.generated = match &column.generated {
                Generated::Stored(sql) if !matches!(sql.as_str(), "ROW START" | "ROW END") => {
                    Generated::Stored(own(sql))
                }
                Generated::Virtual(sql) => Generated::Virtual(own(sql)),
                other => other.clone(),
            };
        }
        for constraint in &mut new.constraints {
            constraint.columns = columns(&constraint.columns);
            constraint.definition = match constraint.kind {
                ConstraintKind::Check => own(&constraint.definition),
                _ => self.behind_name(&constraint.definition, name),
            };
            if constraint.kind != ConstraintKind::Check {
                continue;
            }
            // MariaDB calls a check that belongs to a column like the column.
            if constraint.columns.len() == 1 && self.is_maria {
                constraint.name.clone_from(&constraint.columns[0]);
            } else if new_name.name != name.name
                && !self.is_maria
                && let Some(number) = numbered(&constraint.name, &name.name, "_chk_")
            {
                constraint.name = format!("{}_chk_{number}", new_name.name);
            }
        }
        for key in &mut new.foreign_keys {
            let target = key.references.clone();
            key.columns = columns(&key.columns);
            for column in &mut key.referenced_columns {
                *column = self.column(&target, column);
            }
            key.references = self.relation(&target);
            if new_name.name != name.name
                && let Some(number) = numbered(&key.name, &name.name, "_ibfk_")
            {
                key.name = format!("{}_ibfk_{number}", new_name.name);
            }
            key.definition = parts::foreign_key(key);
        }
        for index in &mut new.indexes {
            for column in index.columns.iter_mut().flatten() {
                *column = self.column(name, column);
            }
            for key in &mut index.keys {
                let edits = self.own_edits(&key.expression, name, true);
                key.expression = apply(&key.expression, edits);
            }
            index.definition = self.behind_name(&index.definition, name);
            let edits = self.qualified_edits(&index.definition, &[]);
            index.definition = apply(&index.definition, edits);
        }
        let texts = [&mut new.partitions, &mut new.partition_key];
        for text in texts.into_iter().flatten() {
            *text = own(text);
        }
        for trigger in &mut new.triggers {
            trigger.definition = self.trigger(&trigger.definition, name, reach);
        }
        new
    }

    /// Only within the parentheses, as an index can be called like a column.
    fn behind_name(&self, sql: &str, table: &ObjectName) -> String {
        let open = tokens(sql, &RULES)
            .map(|token| token.range)
            .find(|range| &sql[range.clone()] == "(");
        let Some(open) = open else {
            return sql.to_owned();
        };
        let (head, list) = sql.split_at(open.start);
        let mut edits = self.own_edits(list, table, true);
        // A comment is a string, and `USING` and the like aren't names.
        edits.retain(|(range, _)| {
            let before = &list[..range.start];
            let mut depth = 0;
            for token in tokens(before, &RULES) {
                match &before[token.range] {
                    "(" => depth += 1,
                    ")" => depth -= 1,
                    _ => {}
                }
            }
            depth > 0
        });
        format!("{head}{}", apply(list, edits))
    }

    fn references(&self, objects: &[ObjectRef]) -> Vec<ObjectRef> {
        let new = objects.iter().map(|object| {
            let name = match object.kind {
                ObjectKind::Routine(_) => {
                    let key = (false, object.name.clone());
                    self.routines.get(&key).unwrap_or(&object.name).clone()
                }
                _ => self.relation(&object.name),
            };
            ObjectRef {
                name,
                ..object.clone()
            }
        });
        new.collect()
    }

    /// The whole catalog under its new names.
    pub fn project(&self, old: &Catalog, reach: Reach) -> Catalog {
        if self.is_empty() {
            return old.clone();
        }
        let mut schemas: HashMap<String, Schema> = HashMap::new();
        for schema in &old.schemas {
            let bare = Schema {
                relations: Vec::new(),
                routines: Vec::new(),
                sequences: Vec::new(),
                events: Vec::new(),
                ..(**schema).clone()
            };
            schemas.insert(schema.name.clone(), bare);
        }
        let mut at = |name: &str, add: &mut dyn FnMut(&mut Schema)| {
            let schema = schemas.entry(name.to_owned()).or_insert_with(|| Schema {
                name: name.to_owned(),
                loaded: true,
                ..Schema::default()
            });
            add(schema);
        };
        for schema in &old.schemas {
            let named = |name: &str| ObjectName::new(schema.name.clone(), name);
            for relation in &schema.relations {
                let name = named(&relation.name);
                let new_name = self.relation(&name);
                let mut new = match relation.kind {
                    RelationKind::View => Relation {
                        name: new_name.name.clone(),
                        ..relation.clone()
                    },
                    _ => self.table(&name, relation, reach),
                };
                if let (Some(query), Reach::All) = (&relation.definition, reach) {
                    new.definition = Some(self.query(query, &schema.name, old));
                    new.depends_on = self.references(&relation.depends_on);
                }
                at(&new_name.schema, &mut |s| s.relations.push(new.clone()));
            }
            for routine in &schema.routines {
                let name = named(&routine.name);
                let key = (routine.kind == RoutineKind::Procedure, name);
                let mut routine = routine.clone();
                let mut place = schema.name.clone();
                if let Some(new) = self.routines.get(&key) {
                    place.clone_from(&new.schema);
                    routine.name.clone_from(&new.name);
                    routine.definition = routine.definition.map(|sql| renamed(&sql, new));
                }
                at(&place, &mut |s| s.routines.push(routine.clone()));
            }
            for sequence in &schema.sequences {
                let new = self.relation(&named(&sequence.name));
                let sequence = Sequence {
                    name: new.name.clone(),
                    ..sequence.clone()
                };
                at(&new.schema, &mut |s| s.sequences.push(sequence.clone()));
            }
            for event in &schema.events {
                let mut event = event.clone();
                let mut place = schema.name.clone();
                if let Some(new) = self.events.get(&named(&event.name)) {
                    place.clone_from(&new.schema);
                    event.name.clone_from(&new.name);
                    event.definition = renamed(&event.definition, new);
                }
                at(&place, &mut |s| s.events.push(event.clone()));
            }
        }
        let mut schemas: Vec<_> = schemas.into_values().collect();
        schemas.sort_by(|a, b| a.name.cmp(&b.name));
        for schema in &mut schemas {
            schema.relations.sort_by(|a, b| a.name.cmp(&b.name));
            schema.sequences.sort_by(|a, b| a.name.cmp(&b.name));
            schema.events.sort_by(|a, b| a.name.cmp(&b.name));
            schema
                .routines
                .sort_by(|a, b| (&a.name, &a.signature).cmp(&(&b.name, &b.signature)));
        }
        Catalog {
            schemas: schemas.into_iter().map(Arc::new).collect(),
            server: old.server.clone(),
        }
    }
}

/// A `CREATE` statement with another name in it.
pub fn renamed(sql: &str, name: &ObjectName) -> String {
    match parts::header(sql) {
        Some(header) => apply(sql, vec![(header.name_range, qualified(name))]),
        None => sql.to_owned(),
    }
}

/// The columns that a trigger names with `NEW` or `OLD`, in lower case.
pub(super) fn row_columns(sql: &str) -> Vec<(Range<usize>, String)> {
    let tokens: Vec<Token> = tokens(sql, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let text = |ix: usize| tokens.get(ix).map_or("", |token| &sql[token.range.clone()]);
    let mut found = Vec::new();
    for ix in 0..tokens.len().saturating_sub(2) {
        let is_row = ["new", "old"]
            .iter()
            .any(|row| text(ix).eq_ignore_ascii_case(row));
        if !is_row || text(ix + 1) != "." || ix > 0 && text(ix - 1) == "." {
            continue;
        }
        let name = match text(ix + 2).strip_prefix('"') {
            Some(name) => name.trim_end_matches('"').replace("\"\"", "\""),
            None => bare(text(ix + 2)),
        };
        found.push((tokens[ix + 2].range.clone(), name.to_lowercase()));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> ObjectName {
        ObjectName::new("shop", "orders")
    }

    fn names() -> Names {
        let kind = ObjectKind::Relation(RelationKind::Table);
        let renames = Renames {
            objects: vec![(
                ObjectRef::new(kind, table()),
                ObjectName::new("shop", "or`der"),
            )],
            columns: vec![
                (table(), "id".into(), "number".into()),
                (table(), "Left".into(), "the end".into()),
            ],
            labels: Vec::new(),
        };
        Names::new(&renames, false)
    }

    #[test]
    fn names_change_and_everything_else_stays() {
        let names = names();
        for (old, new) in [
            ("CHECK ((`id` > 0))", "CHECK ((`number` > 0))"),
            (
                "left(`LEFT`,2) = 'id' and ID > 1 collate id",
                "left(`the end`,2) = 'id' and `number` > 1 collate id",
            ),
            (
                "PARTITION BY RANGE (`id`)\n(\n  PARTITION `id` VALUES LESS THAN (1))",
                "PARTITION BY RANGE (`number`)\n(\n  PARTITION `id` VALUES LESS THAN (1))",
            ),
        ] {
            assert_eq!(names.own(old, &table()), new);
        }
        let index = "CREATE INDEX `id` ON `shop`.`orders` (`id`(10), (lower(`left`))) \
                     USING BTREE COMMENT 'id'";
        assert_eq!(
            names.behind_name(index, &table()),
            "CREATE INDEX `id` ON `shop`.`orders` (`number`(10), (lower(`the end`))) \
             USING BTREE COMMENT 'id'"
        );
        let trigger = "CREATE TRIGGER `shop`.`t` BEFORE INSERT ON `shop`.`orders` FOR EACH ROW\n\
                       set new.id = (select id from x), NEW.`left` = old.other";
        assert_eq!(
            names.trigger(trigger, &table(), Reach::All),
            "CREATE TRIGGER `shop`.`t` BEFORE INSERT ON `shop`.`or``der` FOR EACH ROW\n\
             set new.`number` = (select id from x), NEW.`the end` = old.other"
        );
        assert!(
            names
                .trigger(trigger, &table(), Reach::Server)
                .contains("new.id")
        );
    }

    #[test]
    fn queries_keep_the_names_of_their_result() {
        let relation = |name: &str| Relation {
            name: name.into(),
            columns: ["id", "left"]
                .map(|name| Column {
                    name: name.into(),
                    ..Column::default()
                })
                .into(),
            ..Relation::default()
        };
        let catalog = Catalog {
            schemas: vec![Arc::new(Schema {
                name: "shop".into(),
                loaded: true,
                relations: vec![relation("customers"), relation("orders")],
                ..Schema::default()
            })],
            server: None,
        };
        for (old, new) in [
            (
                "select `o`.`id` AS `id`,`c`.`id` AS `customer` from (`shop`.`orders` `o` \
                 join `shop`.`customers` `c` on((`o`.`id` = `c`.`id`)))",
                "select `o`.`number` AS `id`,`c`.`id` AS `customer` from (`shop`.`or``der` `o` \
                 join `shop`.`customers` `c` on((`o`.`number` = `c`.`id`)))",
            ),
            (
                "select `shop`.`orders`.`id` AS `id` from `shop`.`orders` \
                 where (`shop`.`orders`.`left` = 'id')",
                "select `shop`.`or``der`.`number` AS `id` from `shop`.`or``der` \
                 where (`shop`.`or``der`.`the end` = 'id')",
            ),
        ] {
            assert_eq!(names().query(old, "shop", &catalog), new);
        }
    }

    #[test]
    fn numbers_the_server_gave() {
        assert_eq!(numbered("orders_ibfk_12", "orders", "_ibfk_"), Some("12"));
        assert_eq!(numbered("orders_ibfk_x", "orders", "_ibfk_"), None);
        assert_eq!(numbered("other_ibfk_1", "orders", "_ibfk_"), None);
    }
}
