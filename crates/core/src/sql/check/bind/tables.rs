//! The tables of `from`, and what they are joined on.

use super::*;

impl<'a> Binder<'a> {
    pub(super) fn tables(
        &mut self,
        from: &'a [From],
        level: &mut Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) {
        for from in from {
            self.from(from, level, outer, with);
        }
        self.duplicates(level);
    }

    fn duplicates(&mut self, level: &Level<'a>) {
        for (ix, table) in level.tables.iter().enumerate() {
            let same = |other: &&Rc<Table>| {
                if self.grammar.mysql.is_some() {
                    return self.is_same_place(other, table);
                }
                // Tables of two schemas may have the same name.
                other.name == table.name
                    && (other.renamed || table.renamed || other.schema == table.schema)
            };
            if table.name.is_some() && level.tables[..ix].iter().any(|other| same(&other)) {
                let name = table.name.unwrap_or_default();
                let message = format!("There are two tables called “{name}”. Give one an alias.");
                let range = table.range.clone();
                self.add(ProblemKind::DuplicateName, range, message, Vec::new());
            }
        }
    }

    fn from(
        &mut self,
        from: &'a From,
        level: &mut Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) {
        let join = match from {
            From::Item(item) => {
                let table = self.item(item, level, outer, with);
                self.push(level, table);
                return;
            }
            From::Join(join) => join,
        };
        // Only the columns of its own tables can be merged. The others can
        // still be used by functions in here, as if they were further out.
        let before = Level {
            id: level.id,
            tables: level.tables.clone(),
            plain: std::mem::take(&mut level.plain),
            complete: std::mem::replace(&mut level.complete, true),
            aliases: Rc::default(),
        };
        let around = Scope {
            level: &before,
            outer,
            aliases: false,
        };
        let outer = Some(&around);
        let first = level.tables.len();
        self.from(&join.left, level, outer, with);
        let middle = (level.tables.len(), level.plain.len());
        let left_complete = level.complete;
        level.complete = true;
        self.from(&join.right, level, outer, with);
        let right_complete = level.complete;
        level.complete = left_complete && right_complete;
        match &join.condition {
            Condition::Cross | Condition::Missing => {}
            Condition::Natural => {
                let (left, right) = level.plain.split_at(middle.1);
                let same: Vec<&str> = left
                    .iter()
                    .map(|(name, _)| *name)
                    .filter(|name| right.iter().any(|(other, _)| self.same(other, name)))
                    .collect();
                if level.complete {
                    self.merge(&mut level.plain, middle.1, &same);
                } else {
                    // Any of them may be one or two.
                    level.plain.clear();
                }
            }
            Condition::Using(names) => {
                for name in names {
                    let (left, right) = level.plain.split_at(middle.1);
                    let has = |side: &[(&str, usize)]| {
                        side.iter().any(|(own, _)| self.same(own, &name.text))
                    };
                    let side = if !has(left) && left_complete {
                        "left"
                    } else if !has(right) && right_complete {
                        "right"
                    } else {
                        continue;
                    };
                    let names: Vec<&str> = match side {
                        "left" => left.iter().map(|(name, _)| *name).collect(),
                        _ => right.iter().map(|(name, _)| *name).collect(),
                    };
                    let fixes = self.renames(&name.text, name.range.clone(), names);
                    let message = format!(
                        "There is no column “{}” on the {side} side of this join.",
                        name.text
                    );
                    self.add(
                        ProblemKind::UnknownColumn,
                        name.range.clone(),
                        message,
                        fixes,
                    );
                }
                let names: Vec<&str> = names.iter().map(|name| name.text.as_str()).collect();
                self.merge(&mut level.plain, middle.1, &names);
            }
            Condition::On(condition) => {
                // Only the tables of this join can be used, but others get a
                // place, so that the numbers stay the same.
                let scope = Scope {
                    level,
                    outer,
                    aliases: false,
                };
                let seen = self.seen.len();
                self.expr(condition, &scope, with);
                let used = self.seen[seen..].iter().map(|place| Some((*place)?.1));
                self.links.push((level.id, used.collect()));
                self.join_condition(condition, seen, level, first..middle.0);
            }
        }
        level.complete &= before.complete;
        let own = std::mem::replace(&mut level.plain, before.plain);
        level.plain.extend(own);
    }

    /// Makes one column of two, for `using` and `natural`.
    fn merge(&self, plain: &mut Vec<(&str, usize)>, middle: usize, names: &[&str]) {
        let mut ix = 0;
        plain.retain(|(name, _)| {
            ix += 1;
            ix <= middle || !names.iter().any(|other| self.same(other, name))
        });
    }

    /// A join whose condition compares a table with itself is a mistake.
    fn join_condition(
        &mut self,
        condition: &Expr,
        seen: usize,
        level: &Level<'a>,
        left: Range<usize>,
    ) {
        let ExprKind::Binary(operator, sides) = &condition.kind else {
            return;
        };
        let is_column = |expr: &Expr| matches!(expr.kind, ExprKind::Column(_));
        if operator != "=" || !is_column(&sides.0) || !is_column(&sides.1) {
            return;
        }
        let [Some(one), Some(other)] = &self.seen[seen..] else {
            return;
        };
        if one != other || one.0 != level.id {
            return;
        }
        let right = left.end..level.tables.len();
        let missing = match left.contains(&one.1) {
            true if right.len() == 1 => right.start,
            false if left.len() == 1 => left.start,
            _ => return,
        };
        let name = level.tables[missing].name.unwrap_or("the other table");
        let message = format!("This compares a table with itself, not with {name}.");
        self.add(
            ProblemKind::JoinCondition,
            condition.range.clone(),
            message,
            Vec::new(),
        );
    }

    fn item(
        &mut self,
        item: &'a Item,
        level: &Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Table<'a> {
        let alias = item.alias.as_ref();
        let inside = Scope {
            level,
            outer,
            aliases: false,
        };
        match &item.source {
            Source::Table(path) => self.table(path, alias, &item.columns, with, item.range.clone()),
            Source::Query(statement) => {
                let outer = if item.lateral { Some(&inside) } else { outer };
                let columns = self.statement(statement, outer, with);
                self.too_many_names(&item.columns, &columns);
                Table {
                    name: alias.map(|name| name.text.as_str()),
                    schema: None,
                    renamed: true,
                    columns: renamed(columns, &item.columns),
                    relation: None,
                    range: item.range.clone(),
                    one_row: matches!(statement, Statement::Query(query) if is_one_row(query)),
                    lateral: item.lateral,
                }
            }
            Source::Functions {
                calls,
                ordinality,
                defined,
            } => {
                let mut all: Vec<Option<&'a str>> = Vec::new();
                let mut complete = true;
                for call in calls {
                    self.expr(call, &inside, with);
                    let ExprKind::Call(call) = &call.kind else {
                        continue;
                    };
                    // A single column gets the name of the table.
                    let only = calls.len() == 1;
                    let name = alias.filter(|_| only).or(call.path.last());
                    match self.function_columns(&call.path, name) {
                        Some(names) => all.extend(names),
                        None => complete = false,
                    }
                }
                if *defined {
                    all = item.columns.iter().map(|c| Some(&*c.text)).collect();
                    complete = true;
                }
                if *ordinality {
                    all.push(Some("ordinality"));
                }
                let columns = Columns {
                    names: all.into(),
                    complete,
                };
                let own = match calls.as_slice() {
                    [
                        Expr {
                            kind: ExprKind::Call(call),
                            ..
                        },
                    ] => call.path.last(),
                    _ => None,
                };
                Table {
                    name: alias.or(own).map(|name| name.text.as_str()),
                    schema: None,
                    renamed: true,
                    columns: renamed(columns, &item.columns),
                    relation: None,
                    range: item.range.clone(),
                    one_row: false,
                    lateral: true,
                }
            }
        }
    }

    /// The columns of a function, if there is no doubt about which it is.
    fn function_columns(
        &self,
        path: &'a [Name],
        name: Option<&'a Name>,
    ) -> Option<Vec<Option<&'a str>>> {
        let (own, schema) = match path {
            [name] => (name, None),
            [schema, name] => (name, Some(schema)),
            _ => return None,
        };
        if self.known.touched.has(&own.text) {
            return None;
        }
        let schemas = self.schemas(schema)?;
        let routines = self.routines(&schemas, &own.text);
        let catalog = self.catalog()?;
        // `unnest(a, b)` has two.
        if own.text == "unnest" || routines.is_empty() {
            return None;
        }
        let is_plain = |routine: &&Routine| {
            let Some(returns) = routine.returns.as_deref() else {
                return false;
            };
            let returns = returns.strip_prefix("SETOF ").unwrap_or(returns);
            let returns = returns.trim_end_matches("[]");
            // A row of a table has more columns.
            let is_row = catalog.schemas.iter().any(|schema| {
                schema.relation(returns).is_some()
                    || schema
                        .data_type(returns)
                        .is_some_and(|t| t.kind == DataTypeKind::Composite)
            });
            let has_out = ["OUT ", "INOUT ", "TABLE("];
            !is_row
                && !returns.contains(['.', '('])
                && !["record", "any", "anyelement", "trigger"].contains(&returns)
                && !returns.starts_with("any")
                && !has_out.iter().any(|word| routine.arguments.contains(word))
        };
        routines
            .iter()
            .all(is_plain)
            .then(|| vec![name.map(|name| name.text.as_str())])
    }

    /// A CTE or a table of the database.
    pub(super) fn table(
        &mut self,
        path: &'a [Name],
        alias: Option<&'a Name>,
        names: &'a [Name],
        with: With<'a, '_>,
        range: Range<usize>,
    ) -> Table<'a> {
        let own = path.last();
        let mut table = Table {
            name: alias.or(own).map(|name| name.text.as_str()),
            schema: path.iter().rev().nth(1).map(|name| name.text.as_str()),
            renamed: alias.is_some(),
            columns: Columns::default(),
            relation: None,
            range,
            one_row: false,
            lateral: false,
        };
        if let [name] = path {
            let mut around = with;
            while let Some(ctes) = around {
                if let Some(cte) = {
                    let mut known = ctes.known.iter().rev();
                    known.find(|cte| self.same_table(cte.name, &name.text))
                } {
                    cte.used.set(true);
                    table.columns = renamed(cte.columns.clone(), names);
                    table.one_row = cte.one_row;
                    table.renamed = true;
                    return table;
                }
                around = ctes.outer;
            }
        }
        // Only the message about a missing table knows of the queries.
        let before = self.problems.len();
        let (columns, relation) = self.relation(path);
        if let (Some(name), Some(problem)) = (own, self.problems.get(before))
            && problem.kind == ProblemKind::UnknownTable
            && path.len() == 1
        {
            let mut ctes = Vec::new();
            let mut around = with;
            while let Some(with) = around {
                ctes.extend(with.known.iter().map(|cte| cte.name));
                around = with.outer;
            }
            let mut fixes = self.renames(&name.text, name.range.clone(), ctes);
            let problem = &mut self.problems[before];
            fixes.append(&mut problem.fixes);
            fixes.truncate(4);
            problem.fixes = fixes;
        }
        table.columns = renamed(columns, names);
        table.relation = relation;
        table
    }
}
