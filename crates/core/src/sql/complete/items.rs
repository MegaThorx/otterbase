use std::collections::HashSet;

use super::{Candidate, Found, Item, ItemKind, context::Wanted, phrases};
use crate::{
    catalog::{DataTypeKind, ObjectName, Relation, RelationKind, Routine, RoutineKind, Schema},
    sql::{
        analysis::{
            Clause, Origin, ReferenceKind, ResolvedColumn, ScopeKind, Source, SourceKind, Table,
        },
        format::KeywordCase,
    },
};

impl Found<'_> {
    pub fn collect(&mut self) {
        let qualified = !self.place.qualifier.is_empty();
        let vocabulary = self.request.dialect.vocabulary();
        match self.place.wanted {
            Wanted::Statement => {
                self.keywords(phrases::STATEMENTS, 0);
                self.keywords(vocabulary.statements, -5);
            }
            Wanted::Schema => {
                for schema in &self.request.catalog.schemas {
                    let insert = self.quoted(&schema.name);
                    let candidate = Candidate {
                        kind: ItemKind::Schema,
                        name: &schema.name,
                        weight: if schema.system { -150 } else { 0 },
                    };
                    self.add(&candidate, |_, item| item.insert = insert);
                }
            }
            Wanted::Source { join } => {
                self.tables(true);
                if !qualified {
                    self.ctes();
                    if join {
                        self.joined_tables();
                    }
                    self.keywords(&["lateral", "only", "select"], -200);
                }
                self.functions(true);
            }
            Wanted::Table => {
                self.tables(false);
                if !qualified {
                    self.keywords(&["if exists", "only"], -200);
                }
            }
            Wanted::Condition => {
                if !qualified {
                    self.join_conditions();
                }
                self.values(Clause::On);
            }
            Wanted::Value(clause) => self.values(clause),
            Wanted::TargetColumn { list } => self.target_columns(list),
            Wanted::SharedColumn => self.shared_columns(),
            Wanted::Type => self.types(),
            Wanted::Window => {
                self.keywords(phrases::WINDOW, 100);
                self.columns();
            }
            Wanted::Keyword(clause) => self.after(clause),
            Wanted::Anything { columns } => {
                if columns || qualified {
                    self.columns();
                }
                self.tables(false);
                self.functions(false);
                if !qualified {
                    self.types();
                    self.keywords(phrases::DEFINITIONS, 100);
                    self.keywords(vocabulary.definitions, 100);
                    self.all_keywords();
                }
            }
        }
    }

    fn cased(&self, keyword: &str) -> String {
        let upper = match self.request.keywords {
            KeywordCase::Upper => true,
            KeywordCase::Lower => false,
            KeywordCase::Keep => self.place.upper,
        };
        match upper {
            true => keyword.to_uppercase(),
            false => keyword.to_owned(),
        }
    }

    fn keywords(&mut self, words: &[&str], weight: i32) {
        // Two letters are in most of the phrases somewhere.
        let typed = self.place.typed.to_lowercase();
        let without = self.request.dialect.vocabulary().without;
        for (ix, word) in words.iter().enumerate() {
            let close = typed.is_empty()
                || word.starts_with(&typed)
                || word.split(' ').any(|part| part.starts_with(&typed))
                || initials(word).starts_with(&typed)
                || typed.len() > 3;
            if !close || self.place.quoted || without.contains(word) {
                continue;
            }
            let name = self.cased(word);
            // The lists are in the order of how useful the words are.
            let order = i32::try_from(ix).unwrap_or(0).min(40);
            let candidate = Candidate {
                kind: ItemKind::Keyword,
                name: &name,
                weight: weight - order,
            };
            self.add(&candidate, |_, _| {});
        }
    }

    fn all_keywords(&mut self) {
        if self.place.typed.len() < 2 {
            return;
        }
        let words: Vec<_> = self
            .request
            .dialect
            .keywords()
            .iter()
            .map(|k| k.word)
            .collect();
        for word in words {
            self.keywords(&[word], -300);
        }
    }

    /// What can follow something complete.
    fn after(&mut self, clause: Clause) {
        let kind = self.resolver.analysis.scope(self.place.scope).kind;
        if kind == ScopeKind::Merge {
            return self.keywords(phrases::MERGE, 0);
        }
        let vocabulary = self.request.dialect.vocabulary();
        let more: &[&str] = match clause {
            Clause::From | Clause::Using => vocabulary.after_table,
            Clause::Values => vocabulary.after_values,
            Clause::Select
            | Clause::On
            | Clause::Where
            | Clause::Having
            | Clause::GroupBy
            | Clause::OrderBy
            | Clause::Set => vocabulary.operators,
            _ => &[],
        };
        self.keywords(more, -10);
        let lists: &[&[&str]] = match clause {
            Clause::Select => &[phrases::AFTER_SELECT_LIST, phrases::OPERATORS],
            Clause::From => &[phrases::AFTER_TABLE],
            Clause::On => &[
                phrases::AFTER_JOIN_CONDITION,
                phrases::OPERATORS,
                phrases::AFTER_CONDITION,
            ],
            Clause::Using => &[phrases::AFTER_TABLE],
            Clause::Where | Clause::Having | Clause::GroupBy | Clause::Window => {
                &[phrases::OPERATORS, phrases::AFTER_CONDITION]
            }
            Clause::OrderBy => &[phrases::AFTER_ORDER, phrases::OPERATORS],
            Clause::Limit => &[&["offset", "for update"]],
            Clause::Values => match kind {
                ScopeKind::Insert => &[phrases::AFTER_VALUES, phrases::OPERATORS],
                _ => &[phrases::OPERATORS, phrases::AFTER_CONDITION],
            },
            Clause::Into | Clause::InsertColumns => &[phrases::AFTER_INTO],
            Clause::Target => &[phrases::AFTER_TARGET],
            Clause::Set => &[phrases::AFTER_SET, phrases::OPERATORS],
            Clause::OnConflict => &[phrases::AFTER_CONFLICT],
            Clause::Returning => &[&["as"], phrases::OPERATORS],
            Clause::With => &[phrases::WITH],
            Clause::Other => &[],
        };
        for (ix, list) in lists.iter().enumerate() {
            self.keywords(list, i32::try_from(ix).unwrap_or(0) * -20);
        }
        if clause != Clause::From && clause != Clause::Limit {
            self.keywords(phrases::CASE, -30);
        }
    }

    fn values(&mut self, clause: Clause) {
        self.columns();
        self.functions(false);
        if self.place.qualifier.is_empty() {
            self.keywords(phrases::VALUES, -50);
            self.keywords(phrases::CASE, -60);
            if matches!(clause, Clause::Select) {
                self.keywords(&["from"], -100);
            }
        } else {
            self.tables(false);
        }
    }

    /// The columns of the tables in reach.
    fn columns(&mut self) {
        let (place, resolver) = (self.place, self.resolver);
        let scope = place.scope;
        if let Some((table, schema)) = place.qualifier.split_last() {
            let found = resolver
                .analysis
                .sources(scope)
                .find(|(_, source)| {
                    source
                        .name()
                        .is_some_and(|name| resolver.analysis.same(name, &table.text))
                        && (schema.is_empty() || source.alias.is_none())
                })
                .and_then(|(id, source)| resolver.columns(id, source));
            // The table may only be written later, in a `from` to come.
            let columns = found.or_else(|| {
                let (_, relation) = resolver.relation(&place.qualifier)?;
                Some(columns_of(relation))
            });
            let columns = columns.unwrap_or_default();
            for (ix, column) in columns.iter().enumerate() {
                self.column(column, None, "", 200 - order(ix));
            }
            if columns.len() > 1
                && place.typed.is_empty()
                && !matches!(place.wanted, Wanted::Condition)
            {
                self.all_columns(&columns, &table.text);
            }
            return;
        }
        let mut tables: Vec<(bool, Option<&str>, Vec<ResolvedColumn>)> = Vec::new();
        for (id, source) in resolver.analysis.sources(scope) {
            // `excluded` always has to be named.
            if source.range.is_empty() || source.range.end == place.replace.end {
                self.alias(source);
                continue;
            }
            self.alias(source);
            let columns = resolver.columns(id, source).unwrap_or_default();
            tables.push((id == scope, source.name(), columns));
        }
        let mut seen = HashSet::new();
        let mut several = HashSet::new();
        for (_, _, columns) in &tables {
            for column in columns {
                if !seen.insert(column.name.as_str()) {
                    several.insert(column.name.as_str());
                }
            }
        }
        for (near, table, columns) in &tables {
            for (ix, column) in columns.iter().enumerate() {
                let qualify = several.contains(column.name.as_str());
                let weight = if *near { 150 } else { 50 };
                let prefix = table.filter(|_| qualify);
                self.column(column, prefix, table.unwrap_or(""), weight - order(ix));
            }
        }
        // `order by` and `group by` can use what `select` gives a name.
        if matches!(
            place.wanted,
            Wanted::Value(Clause::OrderBy | Clause::GroupBy)
        ) {
            for output in &resolver.analysis.scope(scope).output {
                if let Some(name) = &output.name
                    && !seen.contains(name.text.as_str())
                    && name.range.end != place.replace.end
                {
                    let insert = self.quoted(&name.text);
                    let candidate = Candidate {
                        kind: ItemKind::Column,
                        name: &name.text,
                        weight: 200,
                    };
                    self.add(&candidate, |_, item| item.insert = insert);
                }
            }
        }
    }

    fn alias(&mut self, source: &Source) {
        let Some(name) = source.name() else { return };
        // What is being typed right now isn't there yet.
        if source.range.end == self.place.replace.end && !source.range.is_empty() {
            return;
        }
        let insert = self.quoted(name);
        let detail = match (&source.alias, &source.kind) {
            (Some(_), SourceKind::Table(path)) => path
                .iter()
                .map(|name| name.text.as_str())
                .collect::<Vec<_>>()
                .join("."),
            _ => String::new(),
        };
        let candidate = Candidate {
            kind: ItemKind::Alias,
            name,
            weight: 90,
        };
        self.add(&candidate, |_, item| {
            item.insert = insert;
            item.detail = detail;
        });
    }

    fn column(&mut self, column: &ResolvedColumn, prefix: Option<&str>, table: &str, weight: i32) {
        if column.name == "?column?" {
            return;
        }
        let mut insert = self.quoted(&column.name);
        if let Some(prefix) = prefix {
            insert = format!("{}.{insert}", self.request.dialect.identifier(prefix));
        }
        let candidate = Candidate {
            kind: ItemKind::Column,
            name: &column.name,
            weight,
        };
        self.add(&candidate, |_, item| {
            item.insert = insert;
            item.comment.clone_from(&column.comment);
            item.detail = match (table.is_empty(), column.type_name.is_empty()) {
                (true, _) => column.type_name.clone(),
                (_, true) => table.to_owned(),
                _ => format!("{}  {table}", column.type_name),
            };
            if let Origin::Table(name, _) = &column.origin
                && table.is_empty()
                && item.detail.is_empty()
            {
                item.detail = name.to_string();
            }
        });
    }

    /// One entry for `t.a, t.b, …` behind `t.`.
    fn all_columns(&mut self, columns: &[ResolvedColumn], table: &str) {
        let table = self.request.dialect.identifier(table);
        let names = columns.iter().enumerate().map(|(ix, column)| {
            let name = self.quoted(&column.name);
            // The first table name is there already.
            match ix {
                0 => name,
                _ => format!("{table}.{name}"),
            }
        });
        let insert = names.collect::<Vec<_>>().join(", ");
        self.every(columns.len(), insert, -100);
    }

    fn every(&mut self, count: usize, insert: String, weight: i32) {
        self.items.push(Item {
            kind: ItemKind::Columns,
            label: "All columns".into(),
            matched: Vec::new(),
            detail: format!("{count} columns"),
            comment: None,
            insert,
            cursor: None,
            score: weight,
        });
    }

    /// Columns of the table that is being changed.
    fn target_columns(&mut self, list: bool) {
        let (place, resolver) = (self.place, self.resolver);
        let scope = resolver.analysis.scope(place.scope);
        let Some(source) = scope.sources.first() else {
            return;
        };
        // `update a join b on … set a.x = 1`
        let changes_several = self.request.dialect.lex_rules().mysql
            && scope.kind == ScopeKind::Update
            && (scope.sources.len() > 1 || !place.qualifier.is_empty());
        if changes_several {
            return self.columns();
        }
        let columns = resolver.columns(place.scope, source).unwrap_or_default();
        // Without those that are assigned already.
        let used: HashSet<&str> = (resolver.analysis.references.iter())
            .filter(|name| {
                name.kind == ReferenceKind::TargetColumn
                    && name.scope == place.scope
                    && name.range.end != place.replace.end
            })
            .filter_map(|name| name.path.last())
            .map(|name| name.text.as_str())
            .collect();
        for (ix, column) in columns.iter().enumerate() {
            let is_used = used.contains(column.name.as_str());
            let weight = if is_used { -100 } else { 200 };
            self.column(column, None, "", weight - order(ix));
        }
        if list && place.typed.is_empty() && used.is_empty() && columns.len() > 1 {
            let names = columns.iter().map(|column| self.quoted(&column.name));
            let insert = names.collect::<Vec<_>>().join(", ");
            self.every(columns.len(), insert, 300);
        }
    }

    /// For `using (…)`.
    fn shared_columns(&mut self) {
        let (scope, resolver) = (self.place.scope, self.resolver);
        let sources = &resolver.analysis.scope(scope).sources;
        let Some((last, before)) = sources.split_last() else {
            return;
        };
        let before: HashSet<String> = before
            .iter()
            .filter_map(|source| resolver.columns(scope, source))
            .flatten()
            .map(|column| column.name)
            .collect();
        for column in resolver.columns(scope, last).unwrap_or_default() {
            if before.contains(&column.name) {
                self.column(&column, None, "", 200);
            }
        }
    }

    fn schemas(&mut self, weight: i32) {
        for schema in &self.request.catalog.schemas {
            let insert = format!("{}.", self.quoted(&schema.name));
            let system = schema.system && schema.name != "information_schema";
            let candidate = Candidate {
                kind: ItemKind::Schema,
                name: &schema.name,
                weight: if system { weight - 150 } else { weight },
            };
            self.add(&candidate, |_, item| item.insert = insert);
        }
    }

    /// Goes through the schemas a name here can come from. The number is how
    /// much an object in it counts, `None` if it needs its schema written.
    fn each_schema(&mut self, mut each: impl FnMut(&mut Self, &Schema, Option<i32>)) {
        let catalog = self.request.catalog;
        match self.place.qualifier.as_slice() {
            [] => {
                for schema in &catalog.schemas {
                    let at = self
                        .request
                        .search_path
                        .iter()
                        .position(|name| *name == schema.name);
                    each(self, schema, at.map(|at| 100 - order(at)));
                }
            }
            [.., name] => {
                if let Some(schema) = catalog.schema(&name.text) {
                    each(self, schema, Some(100));
                }
            }
        }
    }

    fn tables(&mut self, alias: bool) {
        let alias = alias && self.request.aliases && !self.place.before_name;
        let mut taken: HashSet<String> = HashSet::new();
        if alias {
            let sources = self.resolver.analysis.sources(self.place.scope);
            let names = sources
                .filter(|(_, source)| {
                    source.range.start < self.place.start
                        || source.range.start > self.place.replace.end
                })
                .filter_map(|(_, source)| source.name());
            taken.extend(names.map(str::to_owned));
        }
        if self.place.qualifier.is_empty() {
            self.schemas(20);
        }
        self.each_schema(|found, schema, near| {
            if schema.system && near.is_none() {
                return;
            }
            for relation in &schema.relations {
                let candidate = Candidate {
                    kind: relation_kind(relation),
                    name: &relation.name,
                    // Partitions are rarely used by themselves.
                    weight: near.unwrap_or(0)
                        - if relation.partition_of.is_some() {
                            80
                        } else {
                            0
                        }
                        - if schema.system { 150 } else { 0 },
                };
                let place = found.place;
                let quoted = |found: &Self| {
                    let mut insert = found.quoted(&relation.name);
                    if near.is_none() {
                        let schema = found.request.dialect.identifier(&schema.name);
                        insert = format!("{schema}.{insert}");
                    }
                    if alias {
                        insert = format!("{insert} {}", found.new_alias(&relation.name, &taken));
                    }
                    insert
                };
                found.add(&candidate, |found, item| {
                    item.insert = quoted(found);
                    item.comment.clone_from(&relation.comment);
                    item.detail = match place.qualifier.is_empty() {
                        true => schema.name.clone(),
                        false => String::new(),
                    };
                });
            }
        });
    }

    /// The first letters of the words of a name, made unique.
    fn new_alias(&self, table: &str, taken: &HashSet<String>) -> String {
        let mut alias: String = initials(&table.replace(|c: char| !c.is_alphanumeric(), " "));
        alias.retain(|c| c.is_ascii_alphabetic());
        if alias.is_empty() {
            alias.push('t');
        }
        let is_free =
            |name: &str| !taken.contains(name) && self.request.dialect.keyword(name).is_none();
        if is_free(&alias) {
            return alias;
        }
        let numbered = (2..).map(|number| format!("{alias}{number}"));
        numbered
            .into_iter()
            .find(|name| is_free(name))
            .unwrap_or(alias)
    }

    fn ctes(&mut self) {
        let resolver = self.resolver;
        for cte in resolver.analysis.ctes(self.place.scope) {
            if cte.name.range.end == self.place.replace.end {
                continue;
            }
            let insert = self.quoted(&cte.name.text);
            let candidate = Candidate {
                kind: ItemKind::Cte,
                name: &cte.name.text,
                weight: 180,
            };
            self.add(&candidate, |_, item| {
                item.insert = insert;
                item.detail = "with".into();
            });
        }
    }

    /// The tables of this query that are in the database, except the last one
    /// if it is being typed.
    fn joinable(&self) -> Vec<(&str, ObjectName, &Relation)> {
        let (scope, resolver) = (self.place.scope, self.resolver);
        let sources = resolver.analysis.scope(scope).sources.iter();
        sources
            .filter(|source| source.range.end <= self.place.start)
            .filter_map(|source| match resolver.table(scope, source)? {
                Table::Relation(schema, relation) => Some((
                    source.name()?,
                    ObjectName::new(schema.name.clone(), relation.name.clone()),
                    relation,
                )),
                _ => None,
            })
            .collect()
    }

    fn equal(
        &self,
        left: &str,
        left_columns: &[String],
        right: &str,
        columns: &[String],
    ) -> String {
        let quote = |name: &str| self.request.dialect.identifier(name);
        let column = |name: &str| self.quoted(name);
        let pairs = left_columns.iter().zip(columns).map(|(a, b)| {
            format!(
                "{}.{} = {}.{}",
                quote(left),
                column(a),
                quote(right),
                column(b)
            )
        });
        pairs
            .collect::<Vec<_>>()
            .join(&format!(" {} ", self.cased("and")))
    }

    /// What can follow `join … on`, from foreign keys in both directions.
    fn join_conditions(&mut self) {
        let tables = self.joinable();
        let Some(((name, object, relation), before)) = tables.split_last() else {
            return;
        };
        let mut conditions: Vec<(String, String, i32)> = Vec::new();
        for (other_name, other_object, other) in before.iter().rev() {
            for key in relation
                .foreign_keys
                .iter()
                .filter(|key| key.references == *other_object)
            {
                let text = self.equal(name, &key.columns, other_name, &key.referenced_columns);
                conditions.push((text, key.name.clone(), 500));
            }
            for key in other
                .foreign_keys
                .iter()
                .filter(|key| key.references == *object)
            {
                let text = self.equal(name, &key.referenced_columns, other_name, &key.columns);
                conditions.push((text, key.name.clone(), 500));
            }
            // Without a foreign key, equal names are a good guess.
            if conditions.is_empty() {
                let shared = relation.columns.iter().filter(|column| {
                    column.name.ends_with("id")
                        && column.name != "id"
                        && other.column(&column.name).is_some()
                });
                for column in shared.take(3) {
                    let names = std::slice::from_ref(&column.name);
                    let text = self.equal(name, names, other_name, names);
                    conditions.push((text, "Same name".into(), 400));
                }
            }
        }
        for (ix, (text, detail, weight)) in conditions.into_iter().enumerate() {
            let candidate = Candidate {
                kind: ItemKind::Join,
                name: &text,
                weight: weight - order(ix),
            };
            self.add(&candidate, |_, item| item.detail = detail);
        }
    }

    /// Tables with their condition behind `join`, from foreign keys.
    fn joined_tables(&mut self) {
        if self.place.before_name || self.next_is_condition() {
            return;
        }
        let tables = self.joinable();
        let taken: HashSet<String> = tables.iter().map(|(name, ..)| (*name).to_owned()).collect();
        let mut joins: Vec<(ObjectName, String, String)> = Vec::new();
        let catalog = self.request.catalog;
        let written = |object: &ObjectName| {
            let near = self.request.search_path.contains(&object.schema);
            let name = self.quoted(&object.name);
            match near {
                true => name,
                false => format!("{}.{name}", self.request.dialect.identifier(&object.schema)),
            }
        };
        let mut join = |object: ObjectName, columns: &[String], name: &str, others: &[String]| {
            let alias = match self.request.aliases || taken.contains(&object.name) {
                true => self.new_alias(&object.name, &taken),
                false => object.name.clone(),
            };
            let condition = self.equal(&alias, columns, name, others);
            let own = match alias == object.name {
                true => String::new(),
                false => format!(" {alias}"),
            };
            let on = self.cased("on");
            let insert = format!("{}{own} {on} {condition}", written(&object));
            joins.push((object, insert, condition));
        };
        for (name, object, relation) in &tables {
            for key in &relation.foreign_keys {
                join(
                    key.references.clone(),
                    &key.referenced_columns,
                    name,
                    &key.columns,
                );
            }
            for schema in &catalog.schemas {
                for other in &schema.relations {
                    for key in other
                        .foreign_keys
                        .iter()
                        .filter(|key| key.references == *object)
                    {
                        let other = ObjectName::new(schema.name.clone(), other.name.clone());
                        join(other, &key.columns, name, &key.referenced_columns);
                    }
                }
            }
        }
        for (ix, (object, insert, condition)) in joins.into_iter().enumerate() {
            let candidate = Candidate {
                kind: ItemKind::Join,
                name: &object.name,
                weight: 250 - order(ix),
            };
            let on = self.cased("on");
            self.add(&candidate, |_, item| {
                item.insert = insert;
                item.detail = format!("{on} {condition}");
            });
        }
    }

    fn next_is_condition(&self) -> bool {
        let rest = self.request.sql[self.place.replace.end..].trim_start();
        let word = rest.get(..3).unwrap_or("").to_ascii_lowercase();
        word == "on " || word == "usi"
    }

    /// Functions that give a value, or those that give rows.
    fn functions(&mut self, rows: bool) {
        if rows && self.place.typed.is_empty() && self.place.qualifier.is_empty() {
            return;
        }
        let cursor = |item: &mut Item, has_arguments: bool, open: bool| {
            if open {
                return;
            }
            item.insert.push_str("()");
            item.cursor = has_arguments.then(|| item.insert.len() - 1);
        };
        let open = self.place.before_parenthesis;
        let vocabulary = self.request.dialect.vocabulary();
        if !rows && self.place.qualifier.is_empty() {
            for (name, arguments) in vocabulary.functions {
                let candidate = Candidate {
                    kind: ItemKind::Function,
                    name,
                    weight: if vocabulary.common.contains(name) {
                        10
                    } else {
                        -20
                    },
                };
                self.add(&candidate, |_, item| {
                    item.detail = (*arguments).to_owned();
                    item.insert.clone_from(&item.label);
                    cursor(item, *arguments != "()", open);
                });
            }
        }
        self.each_schema(|found, schema, near| {
            if near.is_none() && (schema.system || found.place.typed.is_empty()) {
                return;
            }
            let mut from = 0;
            while let Some(first) = schema.routines.get(from) {
                let same = schema.routines[from..]
                    .iter()
                    .take_while(|other| other.name == first.name)
                    .count();
                let all = &schema.routines[from..from + same];
                from += same;
                let fits = |routine: &&Routine| match rows {
                    true => routine.returns.as_deref().is_some_and(|returns| {
                        returns.starts_with("SETOF ") || returns.starts_with("TABLE(")
                    }),
                    false => routine.kind != RoutineKind::Procedure,
                };
                let mut fitting = all.iter().filter(fits);
                let Some(shown) = fitting.next() else {
                    continue;
                };
                // What only the server itself calls.
                let internal = schema.system
                    && (first.name.starts_with('_')
                        || shown.arguments.contains("internal")
                        || shown.returns.as_deref() == Some("internal"));
                if internal {
                    continue;
                }
                let more = fitting.count();
                let system = if schema.system { 130 } else { 0 };
                let common = match vocabulary.common.contains(&first.name.as_str()) {
                    true if schema.system => 80,
                    _ => 0,
                };
                let candidate = Candidate {
                    kind: ItemKind::Function,
                    name: &first.name,
                    weight: near.unwrap_or(0) - system + common - if rows { 100 } else { 0 },
                };
                found.add(&candidate, |found, item| {
                    item.insert = found.quoted(&first.name);
                    if near.is_none() {
                        let schema = found.request.dialect.identifier(&schema.name);
                        item.insert = format!("{schema}.{}", item.insert);
                    }
                    let returns = shown.returns.as_deref().unwrap_or("");
                    let more = match more {
                        0 => String::new(),
                        _ => format!("  +{more}"),
                    };
                    item.detail = format!("({}) → {returns}{more}", shown.arguments);
                    item.comment.clone_from(&shown.comment);
                    let has_arguments = all.iter().any(|routine| !routine.arguments.is_empty())
                        || shown.kind == RoutineKind::Aggregate;
                    cursor(item, has_arguments, open);
                });
            }
        });
    }

    fn types(&mut self) {
        let vocabulary = self.request.dialect.vocabulary();
        if self.place.qualifier.is_empty() {
            for name in vocabulary.types {
                let candidate = Candidate {
                    kind: ItemKind::Type,
                    name,
                    weight: 50,
                };
                self.add(&candidate, |_, _| {});
            }
        }
        self.each_schema(|found, schema, near| {
            for other in &schema.types {
                // Arrays, and types that belong to tables.
                if schema.system
                    && (other.name.starts_with('_')
                        || vocabulary.types.contains(&other.name.as_str())
                        || other.kind != DataTypeKind::Base)
                {
                    continue;
                }
                let mut insert = found.quoted(&other.name);
                if near.is_none() {
                    let schema = found.request.dialect.identifier(&schema.name);
                    insert = format!("{schema}.{insert}");
                }
                let candidate = Candidate {
                    kind: ItemKind::Type,
                    name: &other.name,
                    weight: near.unwrap_or(0) - if schema.system { 150 } else { 0 },
                };
                found.add(&candidate, |_, item| {
                    item.insert = insert;
                    item.comment.clone_from(&other.comment);
                    item.detail = match other.kind {
                        DataTypeKind::Enum => other.labels.join(", "),
                        _ => schema.name.clone(),
                    };
                });
            }
        });
    }
}

fn order(ix: usize) -> i32 {
    i32::try_from(ix.min(40)).unwrap_or(40)
}

fn initials(words: &str) -> String {
    let words = words.split_whitespace();
    let first = words.filter_map(|word| word.chars().next());
    first.flat_map(char::to_lowercase).collect()
}

fn relation_kind(relation: &Relation) -> ItemKind {
    match relation.kind {
        RelationKind::View | RelationKind::MaterializedView => ItemKind::View,
        _ => ItemKind::Table,
    }
}

fn columns_of(relation: &Relation) -> Vec<ResolvedColumn> {
    let columns = relation.columns.iter().map(|column| ResolvedColumn {
        name: column.name.clone(),
        type_name: column.type_name.clone(),
        category: column.category,
        nullable: column.nullable,
        comment: column.comment.clone(),
        origin: Origin::Unknown,
    });
    columns.collect()
}
