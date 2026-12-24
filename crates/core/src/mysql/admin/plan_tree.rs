//! Reads the tree that MySQL writes as text and, from version 8.3 on, as JSON.
//! Both have the same steps.

use serde_json::{Map, Value};

use super::explain::as_text;
use crate::{
    admin::{Actual, Plan, PlanNode},
    catalog::ObjectName,
};

#[derive(Default)]
struct Reader {
    nodes: Vec<PlanNode>,
    /// The steps as the server writes them.
    operations: Vec<String>,
    /// Those the server gave no cost or number of rows.
    unknown: Vec<bool>,
}

pub fn from_json(map: &Map<String, Value>) -> Option<Plan> {
    map.get("operation")?;
    let mut reader = Reader::default();
    reader.json(map, None, 0);
    let mut plan = reader.finish();
    plan.text = as_text(&plan, &reader.operations);
    Some(plan)
}

pub fn from_text(text: &str) -> Option<Plan> {
    let mut reader = Reader::default();
    // A value with a line break goes on in the next line.
    let mut lines: Vec<(usize, String)> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start_matches(' ');
        match trimmed.strip_prefix("-> ") {
            Some(step) => lines.push(((line.len() - trimmed.len()) / 4, step.to_owned())),
            None if line.is_empty() => {}
            None => {
                let (_, last) = lines.last_mut()?;
                last.push('\n');
                last.push_str(line);
            }
        }
    }
    // The steps above the current one, with their depth in the text.
    let mut above: Vec<(usize, usize)> = Vec::new();
    // Names of subqueries are lines of their own there, but no steps.
    let mut heading: Option<(usize, String)> = None;
    for (depth, line) in lines {
        if line.starts_with("Select #") {
            above.retain(|(other, _)| *other < depth);
            heading = Some((depth, line));
            continue;
        }
        above.retain(|(other, _)| *other < depth);
        let parent = above.last().map(|(_, ix)| *ix);
        let level = parent.map_or(0, |ix| reader.nodes[ix].depth + 1);
        let (operation, numbers) = split_numbers(&line);
        let mut node = node(operation);
        (node.parent, node.depth) = (parent, level);
        node.subplan = heading.take_if(|(at, _)| *at < depth).map(|(_, name)| name);
        let [cost, rows] = ["cost=", "rows="].map(|key| estimate(numbers.0, key));
        node.startup_cost = cost.map_or(0., |(first, _)| first);
        node.total_cost = cost.map_or(0., |(_, all)| all);
        node.estimated_rows = rows.map_or(0., |(_, all)| all);
        node.actual = match numbers.1 {
            "never executed" => Some(Actual::default()),
            numbers => estimate(numbers, "time=").map(|(first, last)| {
                let get = |key: &str| estimate(numbers, key).map_or(0., |(_, all)| all);
                actual(first, last, get("rows="), get("loops="))
            }),
        };
        above.push((depth, reader.nodes.len()));
        reader.add(node, operation.to_owned(), rows.is_none());
    }
    if reader.nodes.is_empty() {
        return None;
    }
    let mut plan = reader.finish();
    plan.text = text.to_owned();
    plan.raw = text.to_owned();
    Some(plan)
}

/// `rows=5` or `cost=1..5` as the first and last number.
fn estimate(numbers: &str, key: &str) -> Option<(f64, f64)> {
    let word = numbers.split(' ').find_map(|word| word.strip_prefix(key))?;
    let (first, last) = word.split_once("..").unwrap_or((word, word));
    Some((first.parse().ok()?, last.parse().ok()?))
}

/// A step, what was expected, and what was measured.
fn split_numbers(line: &str) -> (&str, (&str, &str)) {
    let mut rest = line.trim_end();
    let (mut expected, mut measured) = ("", "");
    if let Some((before, _)) = rest
        .strip_suffix(')')
        .and_then(|inner| inner.rsplit_once("(never executed"))
    {
        (rest, measured) = (before.trim_end(), "never executed");
    } else if let Some((before, inner)) = last_group(rest, "(actual ") {
        (rest, measured) = (before, inner);
    }
    if let Some((before, inner)) = last_group(rest, "(cost=") {
        (rest, expected) = (before, inner);
    } else if let Some((before, inner)) = last_group(rest, "(rows=") {
        (rest, expected) = (before, inner);
    }
    (rest, (expected, measured))
}

fn last_group<'a>(line: &'a str, start: &str) -> Option<(&'a str, &'a str)> {
    let at = line.rfind(start)?;
    let inner = line[at + 1..].strip_suffix(')')?;
    // It could also be part of a condition.
    (!inner.contains(['(', ')'])).then(|| (line[..at].trim_end(), inner))
}

/// The server gives the average of each loop.
fn actual(first: f64, last: f64, rows: f64, loops: f64) -> Actual {
    Actual {
        rows,
        loops,
        time: last * loops,
        own_time: 0.,
        startup: first,
    }
}

/// Everything that the words of a step tell.
fn node(operation: &str) -> PlanNode {
    let mut node = PlanNode::default();
    let operation = operation.trim();
    let parenthesis = operation.find(" (").unwrap_or(operation.len());
    let colon = operation.find(": ").unwrap_or(operation.len());
    let on = operation.find(" on ").unwrap_or(operation.len());
    if on < parenthesis.min(colon) {
        // Table scan on t, Index lookup on t using i (a=1), with index …
        node.kind = operation[..on].to_owned();
        let rest = &operation[on + 4..];
        let end = [" using ", " (", ", "]
            .iter()
            .filter_map(|end| rest.find(end))
            .min();
        let (target, rest) = rest.split_at(end.unwrap_or(rest.len()));
        node.target = Some(target.to_owned());
        if let Some(rest) = rest.strip_prefix(" using ") {
            let end = [" over ", " (", ", "]
                .iter()
                .filter_map(|end| rest.find(end))
                .min();
            let (index, rest) = rest.split_at(end.unwrap_or(rest.len()));
            node.index = Some(index.to_owned());
            let (how, pushed) = match rest.split_once(", with index condition: ") {
                Some((how, pushed)) => (how, Some(pushed)),
                None => (rest, None),
            };
            let how = how.trim().trim_start_matches("over ").trim();
            match how {
                "" => {}
                "(reverse)" => node.kind.push_str(" (backward)"),
                how => node.index_condition = Some(how.to_owned()),
            }
            if let Some(pushed) = pushed {
                node.details
                    .push(("Checked in the index".into(), pushed.to_owned()));
            }
        }
        return node;
    }
    if colon < parenthesis || operation.starts_with("Filter: ") {
        let (kind, about) = operation.split_at(colon);
        let about = about.trim_start_matches(": ").trim().to_owned();
        node.kind = kind.to_owned();
        match kind {
            "Filter" => node.filter = Some(about),
            _ => node.details.push((
                match kind {
                    "Sort" => "By",
                    "Limit" => "At most",
                    _ => "Computes",
                }
                .to_owned(),
                about,
            )),
        }
        return node;
    }
    let (kind, about) = operation.split_at(parenthesis);
    for before in [
        "Insert into",
        "Replace into",
        "Update",
        "Delete from",
        "Materialize CTE",
        "Materialize recursive CTE",
    ] {
        if let Some(target) = kind
            .strip_prefix(before)
            .and_then(|it| it.strip_prefix(' '))
        {
            node.kind = before.to_owned();
            node.target = Some(target.to_owned());
        }
    }
    if node.kind.is_empty() {
        node.kind = kind.to_owned();
    }
    let about = about.trim();
    if !about.is_empty() {
        let name = if kind.contains("join") {
            "Joined by"
        } else {
            "How"
        };
        node.details.push((name.to_owned(), about.to_owned()));
    }
    node
}

impl Reader {
    fn add(&mut self, node: PlanNode, operation: String, is_unknown: bool) {
        self.nodes.push(node);
        self.operations.push(operation);
        self.unknown.push(is_unknown);
    }

    fn json(&mut self, map: &Map<String, Value>, parent: Option<usize>, depth: usize) {
        let number = |key: &str| map.get(key).and_then(Value::as_f64);
        let string = |key: &str| Some(map.get(key)?.as_str()?.to_owned());
        let operation = string("operation").unwrap_or_default();
        let mut node = node(&operation);
        (node.parent, node.depth) = (parent, depth);
        node.subplan = string("heading");
        node.alias = string("alias");
        node.relation = match (string("schema_name"), string("table_name")) {
            (Some(schema), Some(name)) => Some(ObjectName::new(schema, name)),
            _ => None,
        };
        node.startup_cost = number("estimated_first_row_cost").unwrap_or_default();
        node.total_cost = number("estimated_total_cost").unwrap_or_default();
        node.estimated_rows = number("estimated_rows").unwrap_or_default();
        node.actual = number("actual_loops").map(|loops| {
            let get = |key: &str| number(key).unwrap_or_default();
            let [first, last] = ["actual_first_row_ms", "actual_last_row_ms"].map(get);
            actual(first, last, get("actual_rows"), loops)
        });
        if let Some(columns) = map.get("used_columns").and_then(Value::as_array) {
            let columns: Vec<_> = columns.iter().filter_map(Value::as_str).collect();
            node.details
                .push(("Columns".to_owned(), columns.join(", ")));
        }
        let ix = self.nodes.len();
        let is_unknown = number("estimated_rows").is_none();
        self.add(node, operation, is_unknown);
        // First where the rows come from, and then subqueries.
        let mut lists: Vec<_> = map
            .iter()
            .filter(|(key, _)| key.starts_with("inputs"))
            .collect();
        lists.sort_by_key(|(key, _)| *key);
        for (_, list) in lists {
            for child in list.as_array().into_iter().flatten() {
                if let Some(child) = child.as_object() {
                    self.json(child, Some(ix), depth + 1);
                }
            }
        }
    }

    fn finish(&mut self) -> Plan {
        let mut plan = Plan {
            nodes: std::mem::take(&mut self.nodes),
            ..Plan::default()
        };
        // Some steps have no numbers. They get those from below.
        for ix in (0..plan.nodes.len()).rev() {
            if !self.unknown[ix] {
                continue;
            }
            let child = plan.children(ix).next();
            if let Some(child) = child {
                let (cost, rows) = {
                    let child = &plan.nodes[child];
                    (child.total_cost, child.estimated_rows)
                };
                let node = &mut plan.nodes[ix];
                node.total_cost = node.total_cost.max(cost);
                node.estimated_rows = rows;
                node.has_no_estimate = true;
            }
        }
        plan.analyzed = plan.nodes.iter().any(|node| node.actual.is_some());
        // A step that only passes rows on may have no time.
        if plan.analyzed {
            for ix in (0..plan.nodes.len()).rev() {
                if plan.nodes[ix].actual.is_none() {
                    let child = plan.children(ix).next();
                    let below = child.and_then(|child| plan.nodes[child].actual);
                    plan.nodes[ix].actual = below;
                }
            }
        }
        plan.execution_time = plan
            .root()
            .and_then(|root| root.actual)
            .map(|actual| actual.time);
        own_parts(&mut plan);
        plan
    }
}

/// Takes the time and cost of the steps below out of each step.
fn own_parts(plan: &mut Plan) {
    let whole: Vec<_> = plan
        .nodes
        .iter()
        .map(|node| {
            (
                node.actual.map_or(0., |actual| actual.time),
                node.total_cost,
            )
        })
        .collect();
    for ix in 0..plan.nodes.len() {
        let (mut time, mut cost) = whole[ix];
        let is_loop = plan.nodes[ix].kind.starts_with("Nested loop");
        let children: Vec<_> = plan.children(ix).collect();
        for (place, child) in children.iter().enumerate() {
            time -= whole[*child].0;
            // The inner side of a loop runs once for each row of the outer.
            let loops = match is_loop && place > 0 && plan.nodes[*child].subplan.is_none() {
                true => plan.nodes[children[0]].estimated_rows.max(1.),
                false => 1.,
            };
            cost -= whole[*child].1 * loops;
        }
        let node = &mut plan.nodes[ix];
        node.own_cost = cost.max(0.);
        if let Some(actual) = &mut node.actual {
            actual.own_time = time.max(0.);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEASURED: &str = "\
-> Limit: 5 row(s)  (actual time=9..9 rows=5 loops=1)
    -> Nested loop inner join  (cost=35 rows=10) (actual time=1..9 rows=10 loops=1)
        -> Filter: ((o.total > 5.00) and (o.note = '(cost=5)
b'))  (cost=20 rows=10) (actual time=1..5 rows=10 loops=1)
            -> Table scan on o  (cost=20 rows=1.2e+3) (actual time=0.5..4 rows=1200 loops=1)
        -> Single-row index lookup on c using PRIMARY (id=o.customer_id)  (cost=0.5 rows=1) (actual time=0.1..0.2 rows=1 loops=10)
        -> Select #2 (subquery in condition; dependent)
            -> Covering index lookup on i using a b (x=c.id, y='a, b')  (cost=1 rows=2) (never executed)
";

    #[test]
    fn reads_the_text() {
        let plan = from_text(MEASURED).unwrap();
        assert!(plan.analyzed);
        assert_eq!(plan.execution_time, Some(9.));
        let titles: Vec<_> = plan
            .nodes
            .iter()
            .map(|node| (node.depth, node.title()))
            .collect();
        let expected = [
            (0, "Limit"),
            (1, "Nested loop inner join"),
            (2, "Filter"),
            (3, "Table scan on o"),
            (2, "Single-row index lookup on c"),
            (2, "Covering index lookup on i"),
        ];
        assert_eq!(titles, expected.map(|(depth, it)| (depth, it.to_owned())));
        let [limit, join, filter, scan, lookup, subquery] = plan.nodes.as_slice() else {
            unreachable!();
        };
        // It says nothing itself.
        assert_eq!((limit.total_cost, limit.estimated_rows), (35., 10.));
        assert_eq!(join.own_cost, 9.);
        assert_eq!(join.actual.unwrap().own_time, 2.);
        assert!(filter.filter.as_ref().unwrap().ends_with("(cost=5)\nb'))"));
        assert_eq!(filter.actual.unwrap().own_time, 1.);
        assert_eq!(scan.estimated_rows, 1200.);
        assert_eq!(lookup.actual.unwrap().time, 2.);
        assert_eq!(
            lookup.index_condition.as_deref(),
            Some("(id=o.customer_id)")
        );
        assert_eq!(subquery.index.as_deref(), Some("a b"));
        assert!(subquery.subplan.as_ref().unwrap().starts_with("Select #2"));
        assert!(subquery.actual.unwrap().is_skipped());
        assert_eq!(plan.text, MEASURED);
        assert_eq!(from_text(""), None);
    }

    #[test]
    fn steps() {
        for (step, kind, target, index) in [
            ("Update o (buffered)", "Update", Some("o"), None),
            ("Materialize CTE top", "Materialize CTE", Some("top"), None),
            ("Hash", "Hash", None, None),
            (
                "Inner hash join (c.city = o.`status`)",
                "Inner hash join",
                None,
                None,
            ),
            (
                "Index range scan on o using customer over (a < 50), with index condition: (o.a < 50)",
                "Index range scan",
                Some("o"),
                Some("customer"),
            ),
            (
                "Index scan on o using PRIMARY (reverse)",
                "Index scan (backward)",
                Some("o"),
                Some("PRIMARY"),
            ),
            (
                "Group aggregate: sum(a on b)",
                "Group aggregate",
                None,
                None,
            ),
        ] {
            let node = node(step);
            assert_eq!(node.kind, kind, "{step}");
            assert_eq!(node.target.as_deref(), target, "{step}");
            assert_eq!(node.index.as_deref(), index, "{step}");
        }
    }
}
