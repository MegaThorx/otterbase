//! Statements that change rows, and what they may name.

use super::*;

impl<'a> Binder<'a> {
    pub(super) fn statement(
        &mut self,
        statement: &'a Statement,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        match statement {
            Statement::Query(query) => self.query(query, outer, with),
            Statement::Insert(insert) => self.with(&insert.with, outer, with, |this, with| {
                this.insert(insert, outer, with)
            }),
            Statement::Update(update) => self.with(&update.with, outer, with, |this, with| {
                if update.condition.is_none() && !update.by_cursor {
                    this.missing_where("UPDATE", "changes", &update.word, update.end);
                }
                let mut level = this.level();
                this.target(&update.target, &mut level);
                for assignment in &update.set {
                    this.assigned(&assignment.columns, &level);
                }
                this.tables(&update.from, &mut level, outer, with);
                let scope = Scope {
                    level: &level,
                    outer,
                    aliases: false,
                };
                for assignment in &update.set {
                    this.expr(&assignment.value, &scope, with);
                }
                this.condition(update.condition.as_ref(), &update.from, 1, &scope, with);
                this.returning(&update.returning, level, outer, with)
            }),
            Statement::Modify(modify) => self.with(&modify.with, outer, with, |this, with| {
                this.modify(modify, outer, with)
            }),
            Statement::Delete(delete) => self.with(&delete.with, outer, with, |this, with| {
                if delete.condition.is_none() && !delete.by_cursor {
                    this.missing_where("DELETE", "removes", &delete.word, delete.end);
                }
                let mut level = this.level();
                this.target(&delete.target, &mut level);
                this.tables(&delete.from, &mut level, outer, with);
                let scope = Scope {
                    level: &level,
                    outer,
                    aliases: false,
                };
                this.condition(delete.condition.as_ref(), &delete.from, 1, &scope, with);
                this.returning(&delete.returning, level, outer, with)
            }),
        }
    }

    pub(super) fn missing_where(
        &mut self,
        what: &str,
        does: &str,
        word: &Range<usize>,
        end: usize,
    ) {
        let upper = self.sql[word.clone()].starts_with(char::is_uppercase);
        let text = if upper { " WHERE " } else { " where " };
        let mut fix = Fix::insert("Add a WHERE", end, text);
        fix.cursor = Some(end + text.len());
        self.add(
            ProblemKind::MissingWhere,
            word.clone(),
            format!("This {what} {does} every row of the table."),
            vec![fix],
        );
    }

    pub(super) fn returning(
        &mut self,
        output: &'a [Output],
        mut level: Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        // The row as it was and as it is now.
        let Some(target) = level.tables.first().cloned() else {
            return Columns::default();
        };
        let rows: &[_] = match self.grammar.mysql {
            Some(_) => &[],
            None => &["old", "new"],
        };
        for name in rows.iter().copied() {
            let row = Table {
                name: Some(name),
                schema: None,
                renamed: true,
                columns: target.columns.clone(),
                relation: target.relation,
                range: target.range.clone(),
                one_row: false,
                lateral: false,
            };
            level.tables.push(Rc::new(row));
        }
        let scope = Scope {
            level: &level,
            outer,
            aliases: false,
        };
        self.outputs(output, &scope, with)
    }

    /// The table that is changed.
    fn target(&mut self, item: &'a Item, level: &mut Level<'a>) {
        let Source::Table(path) = &item.source else {
            return;
        };
        let (columns, relation) = self.relation(path);
        self.push(
            level,
            Table {
                name: item.alias.as_ref().or(path.last()).map(|n| n.text.as_str()),
                schema: path.iter().rev().nth(1).map(|name| name.text.as_str()),
                renamed: item.alias.is_some(),
                columns,
                relation,
                range: item.range.clone(),
                one_row: false,
                lateral: false,
            },
        );
    }

    pub(super) fn push(&mut self, level: &mut Level<'a>, table: Table<'a>) {
        let place = level.tables.len();
        for column in table.columns.names.iter().copied() {
            match column {
                Some(name) => level.plain.push((name, place)),
                None => level.complete = false,
            }
        }
        level.complete &= table.columns.complete;
        level.tables.push(Rc::new(table));
    }

    /// Columns that get a value have to be in the table.
    fn assigned(&mut self, columns: &'a [Name], level: &Level<'a>) {
        let Some(table) = level.tables.first().cloned() else {
            return;
        };
        let mut before = HashSet::new();
        for column in columns {
            self.column_of(&table, column);
            let name = match self.grammar.mysql {
                Some(_) => column.text.to_lowercase(),
                None => column.text.clone(),
            };
            if !before.insert(name) {
                let message = format!("“{}” is here twice.", column.text);
                self.add(
                    ProblemKind::DuplicateName,
                    column.range.clone(),
                    message,
                    Vec::new(),
                );
            }
        }
    }

    fn insert(
        &mut self,
        insert: &'a Insert,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        let (columns, relation) = self.relation(&insert.table);
        let range = match (insert.table.first(), insert.table.last()) {
            (Some(first), Some(last)) => first.range.start..last.range.end,
            _ => 0..0,
        };
        let path = &insert.table;
        let table = Table {
            name: insert.alias.as_ref().or(path.last()).map(|n| &*n.text),
            schema: path.iter().rev().nth(1).map(|name| name.text.as_str()),
            renamed: insert.alias.is_some(),
            columns,
            relation,
            range,
            one_row: false,
            lateral: false,
        };
        let mut level = self.level();
        self.push(&mut level, table);
        self.assigned(&insert.columns, &level);
        if let Some(rows) = &insert.rows {
            self.insert_count(insert, rows, relation.map(|(_, relation)| relation));
            let given = match (self.grammar.mysql, &rows.body) {
                // A value can use the columns before it.
                (Some(_), Body::Values(values)) => {
                    let scope = Scope {
                        level: &level,
                        outer,
                        aliases: false,
                    };
                    for value in values.iter().flatten() {
                        self.expr(value, &scope, with);
                    }
                    Columns::default()
                }
                _ => self.query(rows, outer, with),
            };
            self.insert_query_count(insert, rows, &given, relation.map(|(_, relation)| relation));
        }
        if let Some(conflict) = &insert.conflict {
            {
                let scope = Scope {
                    level: &level,
                    outer,
                    aliases: false,
                };
                for target in &conflict.target {
                    self.expr(target, &scope, with);
                }
            }
            for assignment in &conflict.set {
                self.assigned(&assignment.columns, &level);
            }
            let row = level.tables.first().map(|table| Table {
                name: Some("excluded"),
                schema: None,
                renamed: true,
                columns: table.columns.clone(),
                relation: table.relation,
                range: table.range.clone(),
                one_row: true,
                lateral: false,
            });
            let mut all = level.clone();
            all.tables.extend(row.map(Rc::new));
            let scope = Scope {
                level: &all,
                outer,
                aliases: false,
            };
            for assignment in &conflict.set {
                self.expr(&assignment.value, &scope, with);
            }
            if let Some(condition) = &conflict.condition {
                self.expr(condition, &scope, with);
            }
        }
        if let Some(duplicate) = &insert.duplicate {
            self.duplicate(duplicate, insert, &level, outer, with);
        }
        self.returning(&insert.returning, level, outer, with)
    }

    /// The number of values against the number of columns.
    fn insert_count(&mut self, insert: &'a Insert, rows: &'a Query, relation: Option<&Relation>) {
        let Body::Values(rows) = &rows.body else {
            return;
        };
        for row in rows {
            if row
                .iter()
                .any(|value| matches!(value.kind, ExprKind::Star(_)))
            {
                continue;
            }
            let (Some(first), Some(last)) = (row.first(), row.last()) else {
                continue;
            };
            let range = first.range.start..last.range.end;
            self.count(insert, row.len(), range, relation);
        }
    }

    fn insert_query_count(
        &mut self,
        insert: &'a Insert,
        rows: &'a Query,
        given: &Columns,
        relation: Option<&Relation>,
    ) {
        if !given.complete || matches!(rows.body, Body::Values(_)) {
            return;
        }
        self.count(insert, given.names.len(), rows.range.clone(), relation);
    }

    fn count(
        &mut self,
        insert: &Insert,
        given: usize,
        range: Range<usize>,
        relation: Option<&Relation>,
    ) {
        let message = match (insert.columns.len(), relation) {
            (0, Some(relation)) if self.grammar.mysql.is_some() => {
                let all = relation.columns.len();
                if given == all || relation.columns.iter().any(mysql::is_invisible) {
                    return;
                }
                let has = count_of(all, "column");
                let are = if given == 1 { "is" } else { "are" };
                let given = count_of(given, "value");
                format!("The table has {has}, but there {are} {given}.")
            }
            // Without names, columns at the end may be missing.
            (0, Some(relation)) if given > relation.columns.len() => {
                let has = count_of(relation.columns.len(), "column");
                let given = count_of(given, "value");
                format!("The table has only {has}, but there are {given}.")
            }
            (0, _) => return,
            (wanted, _) if wanted != given => {
                format!(
                    "{} for {}.",
                    count_of(given, "value"),
                    count_of(wanted, "column")
                )
            }
            _ => return,
        };
        self.add(ProblemKind::ValueCount, range, message, Vec::new());
    }
}
