//! Expressions and the columns in them, and what a condition connects.

use super::*;

impl<'a> Binder<'a> {
    pub(super) fn expr(&mut self, expr: &'a Expr, scope: &Scope<'a, '_>, with: With<'a, '_>) {
        match &expr.kind {
            ExprKind::Null | ExprKind::Constant | ExprKind::Number(_) => {}
            ExprKind::Column(path) => {
                let place = match self.column(path, scope) {
                    Found::Column(place, _) => Some(place),
                    Found::Fine | Found::Wrong => None,
                };
                self.seen.push(place);
            }
            ExprKind::Star(path) => {
                self.star(path, scope, &mut Vec::new());
                self.seen.push(None);
            }
            ExprKind::Query(statement) | ExprKind::Exists(statement) => {
                self.statement(statement, Some(scope), with);
            }
            ExprKind::Binary(operator, sides) => {
                self.null_comparison(operator, expr, &sides.0, &sides.1);
                self.expr(&sides.0, scope, with);
                self.expr(&sides.1, scope, with);
            }
            ExprKind::Call(call) => {
                self.function(call, scope);
                for part in expr.children() {
                    self.expr(part, scope, with);
                }
            }
            ExprKind::And(_) | ExprKind::Cast(_) | ExprKind::Other(_) => {
                for part in expr.children() {
                    self.expr(part, scope, with);
                }
            }
        }
    }

    fn null_comparison(&mut self, operator: &str, expr: &Expr, left: &Expr, right: &Expr) {
        let is_null = |expr: &Expr| matches!(expr.kind, ExprKind::Null);
        let word = match operator {
            "=" => "is null",
            "<>" | "!=" => "is not null",
            _ => return,
        };
        let value = match (is_null(left), is_null(right)) {
            (false, true) => left,
            (true, false) => right,
            _ => return,
        };
        let null = if is_null(left) { left } else { right };
        let upper = self.sql[null.range.clone()].contains("NULL");
        let word = if upper {
            word.to_uppercase()
        } else {
            word.to_owned()
        };
        let text = format!("{} {word}", &self.sql[value.range.clone()]);
        let title = format!("Change to {}", word.to_uppercase());
        self.add(
            ProblemKind::NullComparison,
            expr.range.clone(),
            "Nothing equals NULL, so this is never true.".into(),
            vec![Fix::replace(title, expr.range.clone(), text)],
        );
    }

    fn function(&mut self, call: &'a Call, scope: &Scope<'a, '_>) {
        let (name, schema) = match call.path.as_slice() {
            [name] => (name, None),
            [schema, name] => (name, Some(schema)),
            _ => return,
        };
        if let Some(rules) = self.grammar.mysql {
            return self.my_function(call, name, schema, rules);
        }
        if call.special
            || self.known.touched.has(&name.text)
            || schema.is_some_and(|schema| self.schema_is_unknown(schema))
        {
            return;
        }
        let Some(schemas) = self.schemas(schema) else {
            return;
        };
        // A type works like a function that converts to it.
        if !self.routines(&schemas, &name.text).is_empty()
            || schemas.iter().any(|schema| {
                schema.data_type(&name.text).is_some() || schema.relation(&name.text).is_some()
            })
        {
            return;
        }
        // `name(t)` means `t.name`.
        if let [argument] = call.arguments.as_slice()
            && matches!(argument.kind, ExprKind::Column(_) | ExprKind::Other(_))
        {
            let mut around = Some(scope);
            while let Some(scope) = around {
                let level = scope.level;
                if !level.complete || level.plain.iter().any(|(own, _)| *own == name.text) {
                    return;
                }
                around = scope.outer;
            }
        }
        let catalog = self.catalog();
        let elsewhere = catalog.into_iter().flat_map(|catalog| &catalog.schemas);
        let mut fixes: Vec<Fix> = Vec::new();
        for other in elsewhere.filter(|schema| !schema.system) {
            if schema.is_none() && !self.routines(&[other], &name.text).is_empty() {
                let path = format!("{}.{}", self.quote(&other.name), self.quote(&name.text));
                fixes.push(Fix::replace(
                    format!("Change to {path}"),
                    name.range.clone(),
                    path,
                ));
            }
        }
        fixes.truncate(3);
        let names = schemas.iter().flat_map(|schema| &schema.routines);
        let names = names
            .filter(|routine| !routine.name.starts_with('_'))
            .map(|routine| routine.name.as_str())
            .chain(self.grammar.special_functions.iter().copied());
        fixes.extend(self.renames(&name.text, name.range.clone(), names));
        let message = format!("There is no function “{}”.", name.text);
        self.add(
            ProblemKind::UnknownFunction,
            name.range.clone(),
            message,
            fixes,
        );
    }

    /// The closest table with this name.
    pub(super) fn named<'e>(
        &self,
        name: &Name,
        schema: Option<&Name>,
        scope: &Scope<'a, 'e>,
    ) -> Option<(Place, Rc<Table<'a>>)> {
        let mut around = Some(scope);
        while let Some(scope) = around {
            let found = scope.level.tables.iter().position(|table| {
                table
                    .name
                    .is_some_and(|own| self.same_table(own, &name.text))
                    && schema.is_none_or(|schema| {
                        // On MySQL, an alias is in the schema of its table.
                        self.grammar.mysql.is_some() && table.renamed
                            || !table.renamed
                                && table
                                    .schema
                                    .is_none_or(|own| self.same_schema(own, &schema.text))
                    })
            });
            if let Some(place) = found {
                return Some(((scope.level.id, place), scope.level.tables[place].clone()));
            }
            around = scope.outer;
        }
        None
    }

    pub(super) fn unknown_alias(
        &mut self,
        name: &Name,
        schema: Option<&Name>,
        scope: &Scope<'a, '_>,
    ) {
        let mut tables: Vec<Rc<Table<'a>>> = Vec::new();
        let mut around = Some(scope);
        while let Some(scope) = around {
            tables.extend(scope.level.tables.iter().cloned());
            around = scope.outer;
        }
        // The table is there, but has an alias.
        let hidden = tables.iter().find(|table| {
            table.renamed
                && table
                    .relation
                    .is_some_and(|(_, own)| self.same_table(&own.name, &name.text))
        });
        let range = schema.map_or(name.range.start, |schema| schema.range.start)..name.range.end;
        if let Some(alias) = hidden.and_then(|table| table.name) {
            let message = format!("“{}” is called “{alias}” here.", name.text);
            let quoted = self.quote(alias);
            let fix = Fix::replace(format!("Change to {quoted}"), range.clone(), quoted);
            self.add(ProblemKind::UnknownAlias, range, message, vec![fix]);
            return;
        }
        let names = tables.iter().filter_map(|table| table.name);
        let fixes = self.renames(&name.text, range.clone(), names);
        let message = format!("There is no table “{}” here.", name.text);
        self.add(ProblemKind::UnknownAlias, range, message, fixes);
    }

    /// Whether every table has a column like this, although it isn't listed,
    /// or a function that works like one.
    fn is_hidden(&self, name: &str) -> bool {
        if self.grammar.mysql.is_some() {
            let mut hidden = self.grammar.hidden_columns.iter();
            return hidden.any(|own| own.eq_ignore_ascii_case(name));
        }
        let is_function = || {
            let schemas = self.catalog().into_iter().flat_map(|c| &c.schemas);
            { schemas }.any(|schema| {
                !self.routines(&[schema], name).is_empty() || schema.data_type(name).is_some()
            })
        };
        self.grammar.hidden_columns.contains(&name) || is_function()
    }

    pub(super) fn column_of(&mut self, table: &Rc<Table<'a>>, name: &Name) -> bool {
        let names = &table.columns.names;
        let known = table.columns.complete && names.iter().all(Option::is_some);
        if !known || self.listed(&table.columns, &name.text).is_some() {
            return true;
        }
        let fixes = self.renames(
            &name.text,
            name.range.clone(),
            names.iter().flatten().copied(),
        );
        let message = match table.name {
            Some(table) => format!("“{table}” has no column “{}”.", name.text),
            None => format!("There is no column “{}”.", name.text),
        };
        self.add(
            ProblemKind::UnknownColumn,
            name.range.clone(),
            message,
            fixes,
        );
        false
    }

    pub(super) fn column(&mut self, path: &'a [Name], scope: &Scope<'a, '_>) -> Found<'a> {
        let (name, table, schema) = match path {
            [name] => return self.plain_column(name, scope),
            [table, name] => (name, table, None),
            [schema, table, name] => (name, table, Some(schema)),
            _ => return Found::Fine,
        };
        let Some((place, found)) = self.named(table, schema, scope) else {
            self.unknown_alias(table, schema, scope);
            return Found::Wrong;
        };
        if let Some(own) = self.listed(&found.columns, &name.text) {
            return Found::Column(place, own);
        }
        if self.is_hidden(&name.text) || self.column_of(&found, name) {
            return Found::Column(place, &name.text);
        }
        Found::Wrong
    }

    fn plain_column(&mut self, name: &'a Name, scope: &Scope<'a, '_>) -> Found<'a> {
        let mut around = Some(scope);
        let mut unsure = false;
        let mut is_inside = false;
        while let Some(scope) = around {
            let level = scope.level;
            if (scope.aliases || is_inside)
                && level.aliases.iter().any(|own| self.same(own, &name.text))
            {
                return Found::Fine;
            }
            is_inside = true;
            let mut places = { level.plain.iter() }.filter(|(own, _)| self.same(own, &name.text));
            if let Some((own, place)) = places.next() {
                let others: Vec<usize> = places.map(|(_, place)| *place).collect();
                if others.is_empty() {
                    return match unsure || !level.complete {
                        // Another table may have one, too.
                        true => Found::Fine,
                        false => Found::Column((level.id, *place), own),
                    };
                }
                self.ambiguous(name, level, *place, &others);
                return Found::Wrong;
            }
            if !level.complete {
                unsure = true;
                break;
            }
            around = scope.outer;
        }
        let is_mysql = self.grammar.mysql.is_some();
        if unsure
            || self.grammar.hidden_columns.contains(&&*name.text)
            || (is_mysql && self.is_hidden(&name.text))
        {
            return Found::Fine;
        }
        // A whole row
        if !is_mysql && let Some((place, _)) = self.named(name, None, scope) {
            return Found::Column(place, "");
        }
        let mut names: Vec<&str> = Vec::new();
        let mut tables = 0;
        let mut around = Some(scope);
        while let Some(scope) = around {
            tables += scope.level.tables.len();
            names.extend(scope.level.plain.iter().map(|(name, _)| *name));
            around = scope.outer;
        }
        let fixes = self.renames(&name.text, name.range.clone(), names);
        // Here, double quotes are for texts already.
        let may_be_text = name.quoted && !is_mysql;
        let message = match (tables, may_be_text) {
            // `= "text"`
            (_, true) if fixes.is_empty() => format!(
                "There is no column “{}”. Text goes in single quotes.",
                name.text
            ),
            (0, _) => format!(
                "There is no column “{}”: no table is named here.",
                name.text
            ),
            _ => format!("There is no column “{}”.", name.text),
        };
        let mut fixes = fixes;
        if may_be_text && fixes.is_empty() {
            let text = self.dialect.quote_literal(&name.text);
            fixes.push(Fix::replace(
                format!("Change to {text}"),
                name.range.clone(),
                text,
            ));
        }
        self.add(
            ProblemKind::UnknownColumn,
            name.range.clone(),
            message,
            fixes,
        );
        Found::Wrong
    }

    fn ambiguous(&mut self, name: &Name, level: &Level<'a>, first: usize, others: &[usize]) {
        let places = std::iter::once(&first).chain(others);
        let tables: Vec<&str> = places.filter_map(|p| level.tables[*p].name).collect();
        let fixes = tables.iter().map(|table| {
            let path = format!("{}.{}", self.quote(table), self.quote(&name.text));
            Fix::replace(format!("Change to {path}"), name.range.clone(), path)
        });
        let fixes = fixes.collect();
        let message = format!("“{}” is in {}.", name.text, tables.join(" and "));
        self.add(
            ProblemKind::AmbiguousColumn,
            name.range.clone(),
            message,
            fixes,
        );
    }

    // --- Conditions ---

    /// `where`, and whether it connects all the tables before it. `target` is
    /// how many tables come before those of `from`.
    pub(super) fn condition(
        &mut self,
        condition: Option<&'a Expr>,
        from: &'a [From],
        target: usize,
        scope: &Scope<'a, '_>,
        with: With<'a, '_>,
    ) {
        let mut parts = Vec::new();
        if let Some(condition) = condition {
            conjuncts(condition, &mut parts);
        }
        // Which tables belong together: those of a join do.
        let mut groups: Vec<Range<usize>> = (0..target).map(|ix| ix..ix + 1).collect();
        let mut end = target;
        for from in from {
            end = add_groups(from, end, &mut groups);
        }
        let mut leader: Vec<usize> = (0..groups.len()).collect();
        // Functions and `lateral` queries may use any table before them.
        for (ix, group) in groups.iter().enumerate() {
            let tables = scope.level.tables.get(group.clone()).unwrap_or_default();
            if tables.iter().any(|table| table.lateral) {
                leader[..=ix].fill(0);
            }
        }
        let mut settled = vec![false; groups.len()];
        let mut unsure = false;
        for (_, link) in self.links.extract_if(.., |(id, _)| *id == scope.level.id) {
            let Some(link) = link else {
                unsure = true;
                continue;
            };
            let mut used = link
                .iter()
                .filter_map(|place| groups.iter().position(|group| group.contains(place)));
            if let Some(first) = used.next() {
                used.for_each(|other| unite(&mut leader, first, other));
            }
        }
        for part in parts {
            let seen = self.seen.len();
            self.expr(part, scope, with);
            let mut used: Vec<usize> = Vec::new();
            for place in self.seen.split_off(seen) {
                match place {
                    Some((id, place)) if id == scope.level.id => {
                        used.extend(groups.iter().position(|group| group.contains(&place)));
                    }
                    Some(_) => {}
                    None => unsure = true,
                }
            }
            used.sort_unstable();
            used.dedup();
            match used.as_slice() {
                // `a.id = 1` picks a row by itself.
                [one] => settled[*one] |= picks(part),
                [first, rest @ ..] => {
                    for other in rest {
                        unite(&mut leader, *first, *other);
                    }
                }
                [] => {}
            }
        }
        if groups.len() < 2 || unsure {
            return;
        }
        let tables = &scope.level.tables;
        let counts = |ix: &usize| {
            let group = &groups[*ix];
            let all = tables.get(group.clone()).unwrap_or_default();
            // Without its columns, nobody can tell what it is.
            !settled[*ix]
                && !all.is_empty()
                && all
                    .iter()
                    .all(|table| !table.one_row && !table.lateral && table.columns.complete)
        };
        let mut real = (0..groups.len()).filter(counts);
        let Some(first) = real.next() else {
            return;
        };
        let Some(apart) = real.find(|ix| leader[*ix] != leader[first]) else {
            return;
        };
        let name = |ix: usize| {
            let table = &tables[groups[ix].start];
            table.name.unwrap_or("a query").to_owned()
        };
        let message = format!(
            "No condition connects {} with {}, so every row is combined with every other.",
            name(apart),
            name(first)
        );
        let range = tables[groups[apart].start].range.clone();
        self.add(ProblemKind::CartesianProduct, range, message, Vec::new());
    }
}

/// Whether a condition may choose a single row.
fn picks(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Binary(operator, _) => operator == "=",
        // `in (…)` and the like
        ExprKind::Other(_) => true,
        _ => false,
    }
}

fn count_items(from: &From) -> usize {
    match from {
        From::Item(_) => 1,
        From::Join(join) => count_items(&join.left) + count_items(&join.right),
    }
}

/// The tables that belong together because they are joined, from `start` on.
/// Returns where they end.
fn add_groups(from: &From, start: usize, groups: &mut Vec<Range<usize>>) -> usize {
    if let From::Join(join) = from
        && matches!(join.condition, Condition::Missing)
    {
        let middle = add_groups(&join.left, start, groups);
        return add_groups(&join.right, middle, groups);
    }
    let end = start + count_items(from);
    groups.push(start..end);
    end
}

/// Makes one group of two.
fn unite(leader: &mut [usize], one: usize, other: usize) {
    let (from, to) = (leader[other], leader[one]);
    for leader in leader {
        if *leader == from {
            *leader = to;
        }
    }
}
