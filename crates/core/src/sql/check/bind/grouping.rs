//! Which columns may stand beside `group by` and aggregates.

use super::*;

impl<'a> Binder<'a> {
    pub(super) fn grouping(
        &mut self,
        select: &'a Select,
        order: &'a [Expr],
        scope: &Scope<'a, '_>,
    ) {
        if select.grouping_sets || !self.wants_grouping() {
            return;
        }
        let outputs = || select.output.iter().map(|output| &output.value);
        // MySQL doesn't sort a single row.
        let sorts = self.grammar.mysql.is_none() || !select.group.is_empty();
        let order = if sorts { order } else { &[] };
        let all = || {
            outputs()
                .chain(&select.having)
                .chain(order)
                .chain(&select.windows)
        };
        let mut has_aggregate = false;
        for expr in all() {
            match self.aggregates(expr) {
                Some(has) => has_aggregate |= has,
                None => return,
            }
        }
        // MySQL also takes `having` for a second `where`.
        let is_having = select.having.is_some() && self.grammar.mysql.is_none();
        if !has_aggregate && select.group.is_empty() && !is_having {
            return;
        }
        // What is in `group by`, with numbers and aliases looked up.
        let mut keys: Vec<&'a Expr> = Vec::new();
        for expr in &select.group {
            let expr = match &expr.kind {
                ExprKind::Number(number) => {
                    match number.checked_sub(1).and_then(|ix| select.output.get(ix)) {
                        Some(output) => &output.value,
                        None => return,
                    }
                }
                ExprKind::Column(path) if path.len() == 1 => {
                    let name = &path[0].text;
                    let is_input =
                        { scope.level.plain.iter() }.any(|(own, _)| self.same(own, name));
                    let mut outputs = select.output.iter();
                    let alias = outputs.find(|output| {
                        output
                            .alias
                            .as_ref()
                            .is_some_and(|alias| self.same(&alias.text, name))
                    });
                    match alias {
                        Some(output) if !is_input => &output.value,
                        _ => expr,
                    }
                }
                _ => expr,
            };
            keys.push(expr);
        }
        let mut columns: Vec<(Place, &'a str)> = Vec::new();
        let mut inside: Vec<(Place, &'a str)> = Vec::new();
        for key in &keys {
            if let ExprKind::Column(path) = &key.kind {
                match self.quiet_column(path, scope) {
                    // By a whole row
                    Some((_, "")) | None => return,
                    Some(column) => columns.push(column),
                }
            } else {
                let before = inside.len();
                if !self.columns_in(key, scope, &mut inside) {
                    return;
                }
                // `+1` can stand for a column as well.
                if self.grammar.mysql.is_some() && inside.len() == before {
                    return;
                }
            }
        }
        let mut missing: Vec<(&'a Expr, (Place, &'a str))> = Vec::new();
        let has_mysql = self.grammar.mysql.is_some();
        let is_alias = |expr: &Expr| {
            let ExprKind::Column(path) = &expr.kind else {
                return false;
            };
            let [name] = path.as_slice() else {
                return false;
            };
            let mut outputs = select.output.iter();
            outputs.any(|output| {
                let own = output.alias.as_ref().map(|alias| &*alias.text);
                let own = own.or_else(|| own_name(&output.value));
                own == Some(&*name.text)
                    || (has_mysql && own.is_some_and(|own| ignoring_case(own, &name.text)))
            })
        };
        for expr in outputs().chain(&select.having).chain(&select.windows) {
            if !self.ungrouped(expr, scope, &mut missing) {
                return;
            }
        }
        for expr in order.iter().filter(|expr| !is_alias(expr)) {
            if !self.ungrouped(expr, scope, &mut missing) {
                return;
            }
        }
        if self.grammar.mysql.is_some() {
            columns.append(&mut inside);
            self.my_ungrouped(select, scope, &columns, &mut missing);
        }
        let level = scope.level;
        missing.retain(|(_, (place, name))| {
            // An expression in `group by` may be this one written differently.
            let grouped = columns.contains(&(*place, name)) || inside.contains(&(*place, name));
            if place.0 != level.id || grouped {
                return false;
            }
            let table = &level.tables[place.1];
            // `using` makes one column of two.
            let merged = columns.iter().any(|(other, own)| {
                own == name
                    && *other != *place
                    && level.plain.iter().filter(|(plain, _)| plain == own).count() == 1
            });
            // The primary key decides about all the others.
            let by_key = table
                .relation
                .and_then(|(_, relation)| relation.primary_key());
            let by_key = by_key.is_some_and(|key| {
                { &key.columns }.iter().all(|key| {
                    columns
                        .iter()
                        .any(|(other, own)| other == place && own == key)
                })
            });
            !merged && !by_key
        });
        let mut said = HashSet::new();
        for (expr, column) in missing {
            if !said.insert(column) {
                continue;
            }
            let text = &self.sql[expr.range.clone()];
            let fix = match select.group_end {
                Some(end) => {
                    Fix::insert(format!("Add {text} to GROUP BY"), end, format!(", {text}"))
                }
                None => {
                    // All that are missing at once, because one alone doesn't help.
                    let mut names: Vec<&str> = Vec::new();
                    for output in outputs() {
                        if let ExprKind::Column(_) = output.kind {
                            names.push(&self.sql[output.range.clone()]);
                        }
                    }
                    if !names.contains(&text) {
                        names.push(text);
                    }
                    names.dedup();
                    let names = names.join(", ");
                    let text = format!(" group by {names}");
                    Fix::insert(format!("Add GROUP BY {names}"), select.condition_end, text)
                }
            };
            let message =
                format!("{text} has to be in GROUP BY or inside of an aggregate function.");
            self.add(
                ProblemKind::Grouping,
                expr.range.clone(),
                message,
                vec![fix],
            );
        }
    }

    /// Whether an expression uses an aggregate function. `None` if that isn't
    /// certain.
    fn aggregates(&self, expr: &Expr) -> Option<bool> {
        let mut found = false;
        if let ExprKind::Call(call) = &expr.kind {
            found = !call.over && self.is_aggregate(call)?;
        }
        for part in expr.children() {
            found |= self.aggregates(part)?;
        }
        Some(found)
    }

    fn is_aggregate(&self, call: &Call) -> Option<bool> {
        if call.special {
            return Some(false);
        }
        let (name, schema) = match call.path.as_slice() {
            [name] => (name, None),
            [schema, name] => (name, Some(schema)),
            _ => return None,
        };
        if self.known.touched.has(&name.text) {
            return None;
        }
        if let Some(rules) = self.grammar.mysql {
            return self.my_is_aggregate(name, schema, rules);
        }
        let schemas = self.schemas(schema)?;
        let routines = self.routines(&schemas, &name.text);
        let count = routines
            .iter()
            .filter(|routine| routine.kind == RoutineKind::Aggregate)
            .count();
        match count {
            0 if !routines.is_empty() => Some(false),
            count if count == routines.len() && count > 0 => Some(true),
            _ => None,
        }
    }

    /// What a column is, without noting any problem.
    fn quiet_column(
        &mut self,
        path: &'a [Name],
        scope: &Scope<'a, '_>,
    ) -> Option<(Place, &'a str)> {
        let before = self.problems.len();
        let found = self.column(path, scope);
        self.problems.truncate(before);
        match found {
            Found::Column(place, name) => Some((place, name)),
            Found::Fine | Found::Wrong => None,
        }
    }

    /// Collects the columns of an expression. Returns false if one is unknown.
    pub(super) fn columns_in(
        &mut self,
        expr: &'a Expr,
        scope: &Scope<'a, '_>,
        found: &mut Vec<(Place, &'a str)>,
    ) -> bool {
        match &expr.kind {
            ExprKind::Column(path) => match self.quiet_column(path, scope) {
                Some(column) => found.push(column),
                None => return false,
            },
            ExprKind::Star(_) | ExprKind::Query(_) | ExprKind::Exists(_) => return false,
            _ => {}
        }
        expr.children()
            .into_iter()
            .all(|part| self.columns_in(part, scope, found))
    }

    /// Collects columns outside of aggregate functions. Returns false if
    /// something can't be judged.
    fn ungrouped(
        &mut self,
        expr: &'a Expr,
        scope: &Scope<'a, '_>,
        found: &mut Vec<(&'a Expr, (Place, &'a str))>,
    ) -> bool {
        match &expr.kind {
            ExprKind::Column(path) => {
                match self.quiet_column(path, scope) {
                    Some((_, "")) | None => return false,
                    Some(column) => found.push((expr, column)),
                }
                true
            }
            ExprKind::Star(_) => false,
            // `grouping(a)` and the like
            ExprKind::Call(call) if call.special && call.path[0].text == "grouping" => false,
            ExprKind::Call(call) if !call.over && self.is_aggregate(call) == Some(true) => true,
            _ => expr
                .children()
                .into_iter()
                .all(|part| self.ungrouped(part, scope, found)),
        }
    }
}
