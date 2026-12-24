//! `explain query plan`, whose rows are the number of a step, that of the step
//! above it, something unused, and what it does.

use std::fmt::Write as _;

use crate::{
    Dialect as _, QueryError, Session,
    admin::{ExplainOptions, Plan, PlanFacts, PlanNode, TableFacts, Tip, TipKind},
    catalog::ObjectName,
    dialect::{TokenKind, tokens},
    sqlite::dialect::{RULES, SqliteDialect, unquoted},
};

pub fn statement(statement: &str, options: ExplainOptions) -> Result<String, QueryError> {
    if options.analyze {
        return Err(QueryError::new(
            "SQLite can't measure the steps of a statement. It only tells which ones there are.",
        ));
    }
    let words: Vec<_> = tokens(statement, &RULES)
        .filter(|token| token.kind == TokenKind::Word)
        .take(3)
        .map(|token| statement[token.range].to_ascii_lowercase())
        .collect();
    let first = words.first().map_or("", String::as_str);
    match first {
        "explain" => match words.get(1).map(String::as_str) {
            Some("query") => Ok(statement.to_owned()),
            _ => Err(QueryError::new("This is an explanation already.")),
        },
        "select" | "with" | "values" | "insert" | "update" | "delete" | "replace" => {
            Ok(format!("explain query plan {statement}"))
        }
        _ => Err(QueryError::new(
            "Only statements that read or change rows have a plan.",
        )),
    }
}

pub fn read(text: &str) -> Result<Plan, QueryError> {
    let mut steps: Vec<(i64, i64, &str)> = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(4, '\t');
        let mut number = || parts.next()?.trim().parse::<i64>().ok();
        let step = (|| Some((number()?, number()?, number()?)))();
        match (step, line.splitn(4, '\t').nth(3)) {
            (Some((id, parent, _)), Some(detail)) => steps.push((id, parent, detail)),
            // Names can have line breaks.
            _ if steps.is_empty() => return Err(QueryError::new("This isn't a plan of SQLite.")),
            _ => {}
        }
    }
    let mut plan = Plan {
        raw: text.to_owned(),
        text: "QUERY PLAN\n".to_owned(),
        ..Plan::default()
    };
    plan.nodes.push(PlanNode {
        kind: "Result".into(),
        has_no_estimate: true,
        ..PlanNode::default()
    });
    add(&mut plan, &steps, 0, 0, "");
    Ok(plan)
}

/// Adds the steps below one, each followed by its own.
fn add(plan: &mut Plan, steps: &[(i64, i64, &str)], of: i64, parent: usize, before: &str) {
    let below: Vec<_> = steps.iter().filter(|(_, above, _)| *above == of).collect();
    let depth = plan.nodes[parent].depth + 1;
    // More would only come from something that isn't a plan.
    if depth > 200 {
        return;
    }
    for (ix, (id, _, detail)) in below.iter().enumerate() {
        let is_last = ix + 1 == below.len();
        let _ = writeln!(
            plan.text,
            "{before}{}{detail}",
            if is_last { "`--" } else { "|--" }
        );
        plan.nodes.push(PlanNode {
            parent: Some(parent),
            depth,
            ..step(detail)
        });
        let place = plan.nodes.len() - 1;
        if *id != of {
            let before = format!("{before}{}", if is_last { "   " } else { "|  " });
            add(plan, steps, *id, place, &before);
        }
    }
}

fn step(detail: &str) -> PlanNode {
    let mut node = PlanNode {
        has_no_estimate: true,
        details: vec![("In SQLite's words".into(), detail.to_owned())],
        ..PlanNode::default()
    };
    let (word, rest) = detail.split_once(' ').unwrap_or((detail, ""));
    let is_table = matches!(word, "SCAN" | "SEARCH") && !rest.starts_with("CONSTANT ROW");
    if !is_table {
        if let Some(rest) = detail.strip_prefix("USE TEMP B-TREE FOR ") {
            node.kind = format!("Sort for {rest}");
        } else if word == "MATERIALIZE" && !rest.is_empty() {
            node.kind = "Work out first".into();
            node.target = Some(rest.to_owned());
        } else if word == "CO-ROUTINE" && !rest.is_empty() {
            node.kind = "Work out row by row".into();
            node.target = Some(rest.to_owned());
        } else if let Some(rest) = detail.strip_prefix("BLOOM FILTER ON ") {
            // Tells quickly which rows need no look into the other table.
            node.kind = "Leave out early".into();
            let (target, condition) = rest.split_once(" (").unwrap_or((rest, ""));
            node.target = Some(target.to_owned());
            let condition = condition.trim_end_matches(')');
            node.index_condition = (!condition.is_empty()).then(|| condition.to_owned());
        } else {
            let mut chars = detail.chars();
            let first: String = chars.next().into_iter().collect();
            let is_words = detail
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b" -()0123456789".contains(&b));
            node.kind = match is_words {
                true => first + &chars.as_str().to_lowercase(),
                false => detail.to_owned(),
            };
        }
        return node;
    }
    let mut rest = rest;
    if let Some(inner) = rest.strip_suffix(" LEFT-JOIN") {
        node.details.push(("Join".into(), "left".into()));
        rest = inner;
    }
    let how = [" USING ", " VIRTUAL TABLE "].iter().find_map(|word| {
        let at = rest.find(word)?;
        Some((&rest[..at], &rest[at + 1..]))
    });
    let (target, how) = how.unwrap_or((rest, ""));
    node.target = Some(target.to_owned());
    let how = how.strip_prefix("USING ").unwrap_or(how);
    let condition = how.find(" (").map(|at| how[at + 1..].to_owned());
    let way = how.find(" (").map_or(how, |at| &how[..at]);
    node.kind = match (word, way) {
        ("SCAN", "") => "Read all rows",
        ("SCAN", way) if way.starts_with("COVERING INDEX") => "Read a whole index",
        ("SCAN", way) if way.starts_with("VIRTUAL TABLE") => "Virtual table",
        ("SCAN", _) => "Read all rows by index",
        (_, "INTEGER PRIMARY KEY") => "Find by row number",
        (_, way) if way.starts_with("AUTOMATIC") => "Find by temporary index",
        (_, way) if way.starts_with("COVERING INDEX") => "Find in index alone",
        _ => "Find by index",
    }
    .into();
    if let Some((_, index)) = way.split_once("INDEX ")
        && !way.starts_with("VIRTUAL")
        && !way.starts_with("AUTOMATIC")
    {
        node.index = Some(index.to_owned());
    }
    node.index_condition = condition.map(|text| text.trim_matches(['(', ')']).trim().to_owned());
    node
}

/// What the plan calls a table is its alias, so that has to be looked up in
/// the statement.
pub async fn facts(
    session: &Session,
    statement: &str,
    plan: &Plan,
) -> Result<PlanFacts, QueryError> {
    let rows = session
        .fetch(
            "select l.schema, l.name from pragma_table_list l \
             where l.type = 'table' and l.name not like 'sqlite\\_%' escape '\\'",
        )
        .await?;
    let known: Vec<_> = rows
        .iter()
        .map(|row| ObjectName::new(row.text(0), row.text(1)))
        .collect();
    let words: Vec<_> = tokens(statement, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| unquoted(&statement[token.range]))
        .collect();
    let mut facts = PlanFacts::default();
    for node in &plan.nodes {
        let Some(alias) = &node.target else { continue };
        if facts.aliased(alias).is_some() {
            continue;
        }
        let named = |name: &str| known.iter().find(|it| it.name.eq_ignore_ascii_case(name));
        let table = named(alias).or_else(|| {
            (1..words.len()).find_map(|at| {
                let is_alias = words[at].eq_ignore_ascii_case(alias);
                let mut before = at - 1;
                if words[before].eq_ignore_ascii_case("as") {
                    before = before.checked_sub(1)?;
                }
                is_alias.then(|| named(&words[before])).flatten()
            })
        });
        if let Some(table) = table {
            facts.tables.push(TableFacts {
                name: table.clone(),
                alias: alias.clone(),
                ..TableFacts::default()
            });
        }
    }
    Ok(facts)
}

pub fn tips(plan: &Plan, facts: &PlanFacts) -> Vec<Tip> {
    let mut tips = Vec::new();
    for (ix, node) in plan.nodes.iter().enumerate() {
        if node.kind != "Find by temporary index" {
            continue;
        }
        let (Some(alias), Some(condition)) = (&node.target, &node.index_condition) else {
            continue;
        };
        let mut columns: Vec<&str> = Vec::new();
        for part in condition.split(" AND ") {
            let name = part.split(['=', '<', '>']).next().unwrap_or_default();
            // `(a,b)=(?,?)` and the like are left alone.
            let name = name.trim();
            if !name.is_empty() && !name.contains(['(', ',']) && !columns.contains(&name) {
                columns.push(name);
            }
        }
        if columns.is_empty() {
            continue;
        }
        let list = columns.join(", ");
        let sql = facts.aliased(alias).map(|table| {
            let quoted: Vec<_> = columns
                .iter()
                .map(|c| SqliteDialect.identifier(c))
                .collect();
            // The schema goes with the index, not with the table.
            let index = ObjectName::new(
                &table.name.schema,
                format!("{}_{}_idx", table.name.name, columns.join("_")),
            );
            format!(
                "create index {} on {} ({})",
                super::qualified(&index),
                SqliteDialect.identifier(&table.name.name),
                quoted.join(", ")
            )
        });
        tips.push(Tip {
            kind: TipKind::MissingIndex,
            node: ix,
            title: format!("An index on {alias} ({list}) is missing"),
            why: "SQLite builds one every time the statement runs, and throws it away again. A \
                  real one saves that."
                .into(),
            sql,
        });
    }
    tips
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_are_trees() {
        let text = "3\t0\t0\tMATERIALIZE totals\n8\t3\t216\tSCAN orders USING INDEX by_customer\n\
                    46\t0\t0\tSCAN c\n60\t0\t0\tSEARCH totals USING AUTOMATIC COVERING INDEX \
                    (customer=?) LEFT-JOIN\n82\t0\t0\tUSE TEMP B-TREE FOR ORDER BY";
        let plan = read(text).unwrap();
        let steps: Vec<_> = plan
            .nodes
            .iter()
            .map(|node| (node.depth, node.title()))
            .collect();
        let step = |depth: usize, title: &str| (depth, title.to_owned());
        assert_eq!(
            steps,
            [
                step(0, "Result"),
                step(1, "Work out first on totals"),
                step(2, "Read all rows by index on orders"),
                step(1, "Read all rows on c"),
                step(1, "Find by temporary index on totals"),
                step(1, "Sort for ORDER BY"),
            ]
        );
        assert_eq!(plan.nodes[2].index.as_deref(), Some("by_customer"));
        assert_eq!(plan.nodes[4].index_condition.as_deref(), Some("customer=?"));
        assert_eq!(
            plan.text,
            "QUERY PLAN\n|--MATERIALIZE totals\n|  `--SCAN orders USING INDEX by_customer\n\
             |--SCAN c\n|--SEARCH totals USING AUTOMATIC COVERING INDEX (customer=?) LEFT-JOIN\n\
             `--USE TEMP B-TREE FOR ORDER BY\n"
        );
        assert!(read("Seq Scan on a").is_err());
    }
}
