//! Queries, their `with`, and what they give back.

use super::*;

impl<'a> Binder<'a> {
    /// Binds the `with` queries, then what follows them.
    pub(super) fn with<T>(
        &mut self,
        with: &'a super::tree::With,
        outer: Outer<'a, '_>,
        around: With<'a, '_>,
        inner: impl FnOnce(&mut Self, With<'a, '_>) -> T,
    ) -> T {
        if with.ctes.is_empty() {
            return inner(self, around);
        }
        let mut ctes = Ctes {
            known: Vec::new(),
            outer: around,
        };
        if with.recursive {
            // Each can use all the others.
            let unknown = with.ctes.iter().map(|cte| KnownCte {
                name: &cte.name.text,
                columns: Columns::default(),
                used: Cell::new(false),
                one_row: false,
            });
            ctes.known = unknown.collect();
        }
        for (ix, cte) in with.ctes.iter().enumerate() {
            let before = ctes.known.get(ix).map(|known| known.used.get());
            let mut columns = self.statement(&cte.body, outer, Some(&ctes));
            if !cte.columns.is_empty() {
                self.too_many_names(&cte.columns, &columns);
                columns = renamed(columns, &cte.columns);
            }
            let known = KnownCte {
                name: &cte.name.text,
                columns,
                // Using itself doesn't count.
                used: Cell::new(before.unwrap_or(false)),
                one_row: matches!(&cte.body, Statement::Query(query) if is_one_row(query)),
            };
            match ctes.known.get_mut(ix) {
                Some(place) => *place = known,
                None => ctes.known.push(known),
            }
            if with.ctes[..ix]
                .iter()
                .any(|other| self.same_table(&other.name.text, &cte.name.text))
            {
                let message = format!("There is already a query “{}”.", cte.name.text);
                let range = cte.name.range.clone();
                self.add(ProblemKind::DuplicateName, range, message, Vec::new());
            }
        }
        let result = inner(self, Some(&ctes));
        for (ix, cte) in with.ctes.iter().enumerate() {
            if ctes.known[ix].used.get() || !matches!(cte.body, Statement::Query(_)) {
                continue;
            }
            let message = format!("Nothing uses “{}”.", cte.name.text);
            let fix = self.without_cte(with, ix);
            self.add(
                ProblemKind::UnusedCte,
                cte.name.range.clone(),
                message,
                fix.into_iter().collect(),
            );
        }
        result
    }

    fn without_cte(&self, with: &super::tree::With, ix: usize) -> Option<Fix> {
        let cte = &with.ctes[ix];
        let range = match (with.ctes.get(ix + 1), ix.checked_sub(1)) {
            (Some(next), _) => cte.range.start..next.range.start,
            (None, Some(before)) => with.ctes[before].range.end..cte.range.end,
            // The whole `with` goes.
            (None, None) => {
                let before = self.sql[..cte.range.start].to_ascii_lowercase();
                let start = before.rfind("with")?;
                let rest = &self.sql[cte.range.end..];
                let space = rest.len() - rest.trim_start().len();
                start..cte.range.end + space
            }
        };
        Some(Fix::replace("Remove it".into(), range, ""))
    }

    pub(super) fn too_many_names(&mut self, names: &[Name], columns: &Columns) {
        if !columns.complete || names.len() <= columns.names.len() {
            return;
        }
        let extra = &names[columns.names.len()];
        let message = {
            let count = count_of(columns.names.len(), "column");
            format!("There are only {count} to name.")
        };
        self.add(
            ProblemKind::ValueCount,
            extra.range.clone(),
            message,
            Vec::new(),
        );
    }

    pub(super) fn query(
        &mut self,
        query: &'a Query,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        self.with(&query.with, outer, with, |this, with| {
            let columns = this.body(query, outer, with);
            let nothing = Level {
                complete: true,
                ..Level::default()
            };
            let scope = Scope {
                level: &nothing,
                outer,
                aliases: false,
            };
            for limit in &query.limit {
                this.expr(limit, &scope, with);
            }
            columns
        })
    }

    fn body(&mut self, query: &'a Query, outer: Outer<'a, '_>, with: With<'a, '_>) -> Columns<'a> {
        match &query.body {
            Body::Select(select) => self.select(select, &query.order, outer, with),
            Body::Nested(inner) => self.query(inner, outer, with),
            Body::Table(path) => {
                let mut level = self.level();
                let from = self.table(path, None, &[], with, path_range(path));
                self.push(&mut level, from);
                level
                    .tables
                    .first()
                    .map(|t| t.columns.clone())
                    .unwrap_or_default()
            }
            Body::Values(rows) => {
                let nothing = Level {
                    complete: true,
                    ..Level::default()
                };
                let scope = Scope {
                    level: &nothing,
                    outer,
                    aliases: false,
                };
                for value in rows.iter().flatten() {
                    self.expr(value, &scope, with);
                }
                let count = rows.first().map_or(0, Vec::len);
                let odd = rows.iter().find(|row| row.len() != count);
                if let Some((first, last)) = odd.and_then(|row| Some((row.first()?, row.last()?))) {
                    let range = first.range.start..last.range.end;
                    // Against the columns of an `insert`, it was noted already.
                    let is_known = self.problems.iter().any(|known| known.range == range);
                    if is_known {
                        return Columns::default();
                    }
                    self.add(
                        ProblemKind::ValueCount,
                        range,
                        "This row has another number of values than the first one.".into(),
                        Vec::new(),
                    );
                    return Columns::default();
                }
                Columns {
                    // `column1` and so on
                    names: vec![None; count].into(),
                    complete: true,
                }
            }
            Body::Set(left, right) => {
                let first = self.query(left, outer, with);
                let second = self.query(right, outer, with);
                if first.complete && second.complete && first.names.len() != second.names.len() {
                    let message = format!(
                        "This part has {}, but the one before it has {}.",
                        count_of(second.names.len(), "column"),
                        first.names.len()
                    );
                    self.add(
                        ProblemKind::ValueCount,
                        right.range.clone(),
                        message,
                        Vec::new(),
                    );
                }
                for order in &query.order {
                    self.order_of_set(order, &first);
                }
                first
            }
        }
    }

    /// Behind a `union`, only the names of its columns work.
    fn order_of_set(&mut self, order: &'a Expr, columns: &Columns<'a>) {
        let ExprKind::Column(path) = &order.kind else {
            return;
        };
        let [name] = path.as_slice() else {
            return;
        };
        let known = columns.complete && columns.names.iter().all(Option::is_some);
        if known && self.listed(columns, &name.text).is_none() {
            let names = columns.names.iter().flatten().copied();
            let fixes = self.renames(&name.text, name.range.clone(), names);
            let message = format!("The result has no column “{}”.", name.text);
            self.add(
                ProblemKind::UnknownColumn,
                name.range.clone(),
                message,
                fixes,
            );
        }
    }

    fn select(
        &mut self,
        select: &'a Select,
        order: &'a [Expr],
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        if self.grammar.mysql.is_some() {
            return self.my_select(select, order, outer, with);
        }
        let mut level = self.level();
        self.tables(&select.from, &mut level, outer, with);
        let scope = Scope {
            level: &level,
            outer,
            aliases: false,
        };
        let columns = self.outputs(&select.output, &scope, with);
        self.condition(select.condition.as_ref(), &select.from, 0, &scope, with);
        let is_output = |expr: &Expr| {
            let ExprKind::Column(path) = &expr.kind else {
                return false;
            };
            let [name] = path.as_slice() else {
                return false;
            };
            columns.names.contains(&Some(&*name.text))
        };
        for expr in &select.distinct_on {
            if !is_output(expr) {
                self.expr(expr, &scope, with);
            }
        }
        for expr in &select.group {
            // The columns of the tables go before those of the result.
            let is_input = match &expr.kind {
                ExprKind::Column(path) => path
                    .first()
                    .is_some_and(|name| level.plain.iter().any(|(own, _)| *own == name.text)),
                _ => false,
            };
            if is_input || !is_output(expr) {
                self.expr(expr, &scope, with);
            }
        }
        for expr in select.having.iter().chain(&select.windows) {
            self.expr(expr, &scope, with);
        }
        for expr in order {
            if !is_output(expr) {
                self.expr(expr, &scope, with);
            }
        }
        self.grouping(select, order, &scope);
        columns
    }

    pub(super) fn outputs(
        &mut self,
        output: &'a [Output],
        scope: &Scope<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        let mut names = Vec::new();
        let mut complete = true;
        for column in output {
            if let ExprKind::Star(path) = &column.value.kind {
                complete &= self.star(path, scope, &mut names);
                continue;
            }
            self.expr(&column.value, scope, with);
            let alias = column.alias.as_ref().map(|name| name.text.as_str());
            names.push(alias.or_else(|| own_name(&column.value)));
        }
        Columns {
            names: names.into(),
            complete,
        }
    }

    /// `*` or `t.*`. Returns whether all of its columns are known.
    pub(super) fn star(
        &mut self,
        path: &'a [Name],
        scope: &Scope<'a, '_>,
        names: &mut Vec<Option<&'a str>>,
    ) -> bool {
        let Some((name, before)) = path.split_last() else {
            names.extend(scope.level.plain.iter().map(|(name, _)| Some(*name)));
            return scope.level.complete;
        };
        // `(row).*` has more than one row's columns.
        match self.named(name, before.last(), scope) {
            Some((_, table)) => {
                names.extend(table.columns.names.iter().copied());
                table.columns.complete
            }
            None => {
                self.unknown_alias(name, before.last(), scope);
                false
            }
        }
    }
}

fn path_range(path: &[Name]) -> Range<usize> {
    match (path.first(), path.last()) {
        (Some(first), Some(last)) => first.range.start..last.range.end,
        _ => 0..0,
    }
}
