//! What names mean on MySQL and MariaDB, where that differs.

use super::*;
use crate::{
    catalog::{Column, Generated, RelationKind},
    sql::check::MySqlRules,
};

/// Schemas that the server makes up. Their names are the same in any case.
pub(super) fn is_virtual(schema: &str) -> bool {
    ["information_schema", "performance_schema"]
        .iter()
        .any(|name| name.eq_ignore_ascii_case(schema))
}

/// Whether a table can be there without being listed.
pub(super) fn may_exist(name: &str, schemas: &[&Schema]) -> bool {
    // `seq_1_to_10` of MariaDB
    let is_sequence = name.starts_with("seq_") && name.contains("_to_");
    is_sequence || schemas.is_empty() || schemas.iter().any(|schema| schema.system)
}

/// Left out of `*` and of `insert` without columns.
pub(super) fn is_invisible(column: &Column) -> bool {
    column.options.iter().any(|option| option == "INVISIBLE")
}

impl<'a> Binder<'a> {
    /// Two tables that nobody could tell apart. An alias counts as a table in
    /// the schema of its own.
    pub(super) fn is_same_place(&self, one: &Table, other: &Table) -> bool {
        let same_name = match (one.name, other.name) {
            (Some(one), Some(other)) => self.same_table(one, other),
            _ => false,
        };
        let place = |table: &Table| table.relation.map(|(schema, _)| schema.name.clone());
        let is_known = |table: &Table| table.relation.is_some() || table.columns.complete;
        same_name && is_known(one) && is_known(other) && place(one) == place(other)
    }

    pub(super) fn modify(
        &mut self,
        modify: &'a Modify,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        let is_single = matches!(modify.from.as_slice(), [From::Item(_)]);
        if modify.condition.is_none() && modify.limit.is_none() && is_single {
            let (what, does) = match modify.set.is_empty() {
                true => ("DELETE", "removes"),
                false => ("UPDATE", "changes"),
            };
            self.missing_where(what, does, &modify.word, modify.end);
        }
        let mut level = self.level();
        self.tables(&modify.from, &mut level, outer, with);
        let scope = Scope {
            level: &level,
            outer,
            aliases: false,
        };
        for target in &modify.targets {
            if let Some((name, before)) = target.split_last()
                && self.named(name, before.last(), &scope).is_none()
            {
                self.unknown_alias(name, before.last(), &scope);
            }
        }
        for (path, value) in &modify.set {
            self.column(path, &scope);
            self.expr(value, &scope, with);
        }
        self.condition(modify.condition.as_ref(), &modify.from, 0, &scope, with);
        for expr in modify.order.iter().chain(&modify.limit) {
            self.expr(expr, &scope, with);
        }
        self.returning(&modify.returning, level, outer, with)
    }

    /// `on duplicate key update`
    pub(super) fn duplicate(
        &mut self,
        duplicate: &'a Duplicate,
        insert: &'a Insert,
        level: &Level<'a>,
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) {
        let mut all = level.clone();
        let Some(table) = all.tables.first().cloned() else {
            return;
        };
        {
            let scope = Scope {
                level,
                outer,
                aliases: false,
            };
            for (path, _) in &duplicate.set {
                self.column(path, &scope);
            }
        }
        if let Some((name, columns)) = &duplicate.row {
            // It has the columns that get a value.
            let names = match insert.columns.is_empty() {
                true => table.columns.names.to_vec(),
                false => insert.columns.iter().map(|c| Some(&*c.text)).collect(),
            };
            let own = Columns {
                names: names.into(),
                complete: table.columns.complete,
            };
            all.tables.push(Rc::new(Table {
                name: Some(&name.text),
                schema: None,
                renamed: true,
                columns: renamed(own, columns),
                relation: None,
                range: name.range.clone(),
                one_row: true,
                lateral: false,
            }));
            // Without a name before them, they can be the ones of the row.
            all.complete = false;
        }
        // The tables of the query can be used as well.
        let is_query = { &insert.rows }
            .as_ref()
            .is_some_and(|rows| !matches!(rows.body, Body::Values(_)));
        if is_query {
            return;
        }
        let scope = Scope {
            level: &all,
            outer,
            aliases: false,
        };
        for (_, value) in &duplicate.set {
            self.expr(value, &scope, with);
        }
    }

    pub(super) fn my_select(
        &mut self,
        select: &'a Select,
        order: &'a [Expr],
        outer: Outer<'a, '_>,
        with: With<'a, '_>,
    ) -> Columns<'a> {
        let mut level = self.level();
        self.tables(&select.from, &mut level, outer, with);
        let aliases = select.output.iter().filter_map(|output| {
            let alias = output.alias.as_ref().map(|name| &*name.text);
            alias.or_else(|| own_name(&output.value))
        });
        level.aliases = aliases.collect();
        let mut scope = Scope {
            level: &level,
            outer,
            aliases: false,
        };
        let mut columns = self.outputs(&select.output, &scope, with);
        // `*` leaves out invisible columns.
        let has_star =
            { select.output.iter() }.any(|output| matches!(output.value.kind, ExprKind::Star(_)));
        let has_invisible = level.tables.iter().any(|table| {
            { table.relation }
                .is_some_and(|(_, relation)| relation.columns.iter().any(is_invisible))
        });
        columns.complete &= !(has_star && has_invisible);
        self.condition(select.condition.as_ref(), &select.from, 0, &scope, with);
        scope.aliases = true;
        let rest = select.group.iter().chain(&select.having);
        for expr in rest.chain(&select.windows).chain(order) {
            self.expr(expr, &scope, with);
        }
        scope.aliases = false;
        self.grouping(select, order, &scope);
        // Nobody can say what a column without an alias is called.
        columns
    }

    pub(super) fn my_function(
        &mut self,
        call: &'a Call,
        name: &'a Name,
        schema: Option<&'a Name>,
        rules: MySqlRules,
    ) {
        let lower = name.text.to_lowercase();
        if call.special
            || self.known.touched.has(&name.text)
            || (schema.is_none() && (rules.is_built_in)(&lower))
            || schema.is_some_and(|schema| self.schema_is_unknown(schema))
        {
            return;
        }
        let Some(schemas) = self.schemas(schema) else {
            return;
        };
        let routines = self.routines(&schemas, &name.text);
        let is_procedure = |routine: &&Routine| routine.kind == RoutineKind::Procedure;
        if routines.iter().any(|routine| !is_procedure(routine))
            || schemas.is_empty()
            || schemas.iter().any(|schema| schema.system)
        {
            return;
        }
        let own = schemas.iter().flat_map(|schema| &schema.routines);
        let own = own.filter(|routine| routine.kind != RoutineKind::Procedure);
        let mut names: Vec<&str> = own.map(|routine| routine.name.as_str()).collect();
        if schema.is_none() {
            names.extend((rules.built_in)());
        }
        let fixes = self.renames(&name.text, name.range.clone(), names);
        // It can be one that was installed for the whole server, which no
        // catalog has, unless it looks like a slip.
        if fixes.is_empty() && schema.is_none() {
            return;
        }
        let message = match routines.is_empty() {
            true => format!("There is no function “{}”.", name.text),
            false => format!("“{}” is a procedure, not a function.", name.text),
        };
        let range = name.range.clone();
        self.add(ProblemKind::UnknownFunction, range, message, fixes);
    }

    pub(super) fn my_is_aggregate(
        &self,
        name: &Name,
        schema: Option<&Name>,
        rules: MySqlRules,
    ) -> Option<bool> {
        let lower = name.text.to_lowercase();
        if schema.is_none() && (rules.is_built_in)(&lower) {
            // Of any value it takes one, which is all that matters here.
            return Some(rules.aggregates.contains(&&*lower) || lower == "any_value");
        }
        // Somebody can have written one for MariaDB, or installed one.
        None
    }

    pub(super) fn wants_grouping(&self) -> bool {
        let rules = self.grammar.mysql;
        rules.is_none_or(|rules| rules.full_grouping && !self.known.touched.grouping())
    }

    /// Leaves out columns that others decide about: through a key of their
    /// table, or because a condition makes them equal. Also what isn't certain.
    pub(super) fn my_ungrouped(
        &mut self,
        select: &'a Select,
        scope: &Scope<'a, '_>,
        grouped: &[(Place, &'a str)],
        missing: &mut Vec<(&'a Expr, (Place, &'a str))>,
    ) {
        let mut decided: Vec<(Place, &'a str)> = grouped.to_vec();
        let mut equal = Vec::new();
        let mut parts = Vec::new();
        if let Some(condition) = &select.condition {
            conjuncts(condition, &mut parts);
        }
        for from in &select.from {
            joined_on(from, &mut parts);
        }
        for part in parts {
            let ExprKind::Binary(operator, sides) = &part.kind else {
                continue;
            };
            if !["=", "<=>"].contains(&&**operator) {
                continue;
            }
            let mut side = |expr: &'a Expr| {
                let mut columns = Vec::new();
                self.columns_in(expr, scope, &mut columns)
                    .then_some(columns)
            };
            match (side(&sides.0), side(&sides.1)) {
                (Some(one), Some(other)) => equal.push((one, other)),
                // A query on one side gives a single value.
                (Some(one), None) | (None, Some(one)) => decided.extend(one),
                (None, None) => {}
            }
        }
        let level = scope.level;
        loop {
            let before = decided.len();
            let add = |decided: &mut Vec<_>, column| {
                if !decided.contains(&column) {
                    decided.push(column);
                }
            };
            for (one, other) in &equal {
                for (from, to) in [(one, other), (other, one)] {
                    if from.iter().all(|column| decided.contains(column)) {
                        to.iter().for_each(|column| add(&mut decided, *column));
                    }
                }
            }
            for (ix, table) in level.tables.iter().enumerate() {
                let Some((_, relation)) = table.relation else {
                    continue;
                };
                let place = (level.id, ix);
                let has = |name: &str| {
                    let mut decided = decided.iter();
                    decided.any(|(at, own)| *at == place && ignoring_case(own, name))
                };
                if has_whole_key(relation, has) {
                    for column in &relation.columns {
                        add(&mut decided, (place, column.name.as_str()));
                    }
                }
            }
            if decided.len() == before {
                break;
            }
        }
        missing.retain(|(_, (place, name))| {
            let table = level.tables.get(place.1).filter(|_| place.0 == level.id);
            // Views pass on what they know about their tables.
            let Some((_, relation)) = table.and_then(|table| table.relation) else {
                return false;
            };
            let column = relation.columns.iter().find(|own| own.name == **name);
            relation.kind != RelationKind::View
                && column.is_some_and(|column| !is_computed(column))
                && !decided.contains(&(*place, name))
        });
    }
}

/// The columns it is made of can decide about it.
fn is_computed(column: &Column) -> bool {
    matches!(
        column.generated,
        Generated::Stored(_) | Generated::Virtual(_)
    )
}

/// Whether some key that is never null is part of the columns.
fn has_whole_key(relation: &Relation, has: impl Fn(&str) -> bool) -> bool {
    let is_whole = |columns: &[Option<String>]| {
        !columns.is_empty()
            && columns
                .iter()
                .all(|column| column.as_deref().is_some_and(&has))
    };
    let by_index = { relation.indexes.iter() }
        .filter(|index| index.unique)
        .any(|index| is_whole(&index.columns));
    let by_key = relation
        .primary_key()
        .is_some_and(|key| !key.columns.is_empty() && key.columns.iter().all(|column| has(column)));
    by_index || by_key
}

fn joined_on<'a>(from: &'a From, parts: &mut Vec<&'a Expr>) {
    if let From::Join(join) = from {
        if let Condition::On(condition) = &join.condition {
            conjuncts(condition, parts);
        }
        joined_on(&join.left, parts);
        joined_on(&join.right, parts);
    }
}
