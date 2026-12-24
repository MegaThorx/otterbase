//! Asking for plans, and reading them.

use std::fmt::Write as _;

use serde_json::{Map, Value};

use super::super::dialect::RULES;
use crate::{
    QueryError,
    admin::{Actual, Buffers, ExplainOptions, Plan, PlanNode},
    catalog::ObjectName,
    dialect::{TokenKind, tokens},
};

const BLOCK: f64 = 8192.;

pub fn statement(major: u32, sql: &str, options: ExplainOptions) -> Result<String, QueryError> {
    let sql = without_explain(sql);
    let first = tokens(sql, &RULES).find(|token| {
        token.kind != TokenKind::Comment
            && !(token.kind == TokenKind::Symbol && &sql[token.range.clone()] == "(")
    });
    let first = first.map_or("", |token| &sql[token.range]).to_lowercase();
    let has_plan = [
        "select", "insert", "update", "delete", "merge", "with", "values", "table", "execute",
        "declare",
    ];
    // Of these, only the forms with a query have one, which the server knows.
    if !has_plan.contains(&first.as_str()) && !["create", "refresh"].contains(&first.as_str()) {
        return Err(QueryError::new(match first.is_empty() {
            true => "There is no statement here.".to_owned(),
            false => format!(
                "{} has no plan. Only queries and statements that change rows have one.",
                first.to_uppercase()
            ),
        }));
    }
    let mut wanted = vec!["format json", "verbose", "settings"];
    if options.analyze {
        wanted.extend(["analyze", "buffers", "wal"]);
    }
    if options.generic {
        if major < 16 {
            return Err(QueryError::new(
                "This statement has placeholders such as $1. PostgreSQL can only explain it with \
                 values in their place, or from version 16 on.",
            ));
        }
        wanted.push("generic_plan");
    }
    Ok(format!("explain ({})\n{sql}", wanted.join(", ")))
}

/// The statement itself, if the user already wrote `EXPLAIN` before it.
fn without_explain(sql: &str) -> &str {
    let mut tokens = tokens(sql, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| (token.range.clone(), &sql[token.range]));
    if !tokens
        .next()
        .is_some_and(|(_, word)| word.eq_ignore_ascii_case("explain"))
    {
        return sql;
    }
    let mut depth = 0;
    let mut had_options = false;
    for (range, word) in tokens {
        match word {
            "(" if depth > 0 || !had_options => {
                // `explain (select 1)` has no options.
                let inside = sql[range.end..].trim_start().to_lowercase();
                if depth == 0
                    && ["select", "with", "values", "table", "("]
                        .iter()
                        .any(|word| inside.starts_with(word))
                {
                    return &sql[range.start..];
                }
                (depth, had_options) = (depth + 1, true);
            }
            ")" if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            word if !had_options
                && ["analyze", "analyse", "verbose"].contains(&word.to_lowercase().as_str()) => {}
            _ => return &sql[range.start..],
        }
    }
    ""
}

pub fn read(text: &str) -> Result<Plan, QueryError> {
    let broken = || QueryError::new("The server's plan can't be read.");
    let value: Value = serde_json::from_str(text).map_err(|_| broken())?;
    let top = value.get(0).and_then(Value::as_object).ok_or_else(broken)?;
    let root = top
        .get("Plan")
        .and_then(Value::as_object)
        .ok_or_else(broken)?;
    let mut reader = Reader::default();
    reader.node(root, None, 0, 1.);
    let mut plan = Plan {
        analyzed: root.contains_key("Actual Loops"),
        planning_time: number(top, "Planning Time"),
        execution_time: number(top, "Execution Time"),
        compile_time: top
            .get("JIT")
            .and_then(|jit| jit.get("Timing")?.get("Total")?.as_f64()),
        triggers: Vec::new(),
        settings: Vec::new(),
        text: String::new(),
        raw: text.to_owned(),
        blocks: "Blocks of 8 KB",
        nodes: reader.nodes,
    };
    for trigger in list(top, "Triggers").iter().filter_map(Value::as_object) {
        let name = string(trigger, "Trigger Name").or_else(|| string(trigger, "Constraint Name"));
        plan.triggers.push((
            name.unwrap_or_default(),
            number(trigger, "Time").unwrap_or_default(),
            number(trigger, "Calls").unwrap_or_default(),
        ));
    }
    if let Some(settings) = top.get("Settings").and_then(Value::as_object) {
        let settings = settings
            .iter()
            .map(|(name, value)| (name.clone(), show(value)));
        plan.settings = settings.collect();
    }
    own_times(&mut plan);
    plan.text = as_text(&plan);
    Ok(plan)
}

fn number(map: &Map<String, Value>, key: &str) -> Option<f64> {
    map.get(key)?.as_f64()
}

fn string(map: &Map<String, Value>, key: &str) -> Option<String> {
    Some(map.get(key)?.as_str()?.to_owned())
}

fn list<'a>(map: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    map.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn show(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(all) => all.iter().map(show).collect::<Vec<_>>().join(", "),
        Value::Bool(yes) => (if *yes { "yes" } else { "no" }).to_owned(),
        other => other.to_string(),
    }
}

#[derive(Default)]
struct Reader {
    nodes: Vec<PlanNode>,
}

/// Shown in places of their own, or not worth it.
const ELSEWHERE: [&str; 27] = [
    "Node Type",
    "Plans",
    "Parallel Aware",
    "Async Capable",
    "Relation Name",
    "Schema",
    "Alias",
    "Index Name",
    "Parent Relationship",
    "Subplan Name",
    "Startup Cost",
    "Total Cost",
    "Plan Rows",
    "Plan Width",
    "Actual Startup Time",
    "Actual Total Time",
    "Actual Rows",
    "Actual Loops",
    "Filter",
    "Index Cond",
    "Join Type",
    "Strategy",
    "Partial Mode",
    "Operation",
    "Disabled",
    "Output",
    "Command",
];

impl Reader {
    /// `processes` share the loops of this step.
    fn node(
        &mut self,
        map: &Map<String, Value>,
        parent: Option<usize>,
        depth: usize,
        processes: f64,
    ) {
        let get = |key: &str| number(map, key);
        let loops = get("Actual Loops");
        // Loops of parallel workers happen at the same time.
        let at_once = processes.min(loops.unwrap_or(1.)).max(1.);
        let actual = loops.map(|loops| Actual {
            rows: get("Actual Rows").unwrap_or_default(),
            loops,
            time: get("Actual Total Time").unwrap_or_default() * loops / at_once,
            own_time: 0.,
            startup: get("Actual Startup Time").unwrap_or_default(),
        });
        let relation = string(map, "Relation Name")
            .map(|name| ObjectName::new(string(map, "Schema").unwrap_or_default(), name));
        let alias = string(map, "Alias");
        let index = string(map, "Index Name");
        let target = relation.as_ref().map(|name| name.name.clone());
        let named = [
            "CTE Name",
            "Function Name",
            "Table Function Name",
            "Tuplestore Name",
        ];
        let target = target
            .or_else(|| index.clone())
            .or_else(|| named.iter().find_map(|key| string(map, key)));
        let removed: Vec<_> = [
            "Rows Removed by Filter",
            "Rows Removed by Join Filter",
            "Rows Removed by Index Recheck",
        ]
        .iter()
        .filter_map(|key| get(key))
        .collect();
        let removed_rows = (!removed.is_empty() && loops.is_some())
            .then(|| removed.iter().sum::<f64>() * loops.unwrap_or(1.));
        let (spilled_bytes, needed_memory) = spill(map);
        let ix = self.nodes.len();
        self.nodes.push(PlanNode {
            parent,
            depth,
            kind: kind(map),
            target,
            relation,
            alias,
            index,
            subplan: string(map, "Subplan Name"),
            startup_cost: get("Startup Cost").unwrap_or_default(),
            total_cost: get("Total Cost").unwrap_or_default(),
            own_cost: 0.,
            estimated_rows: get("Plan Rows").unwrap_or_default(),
            has_no_estimate: false,
            width: get("Plan Width").unwrap_or_default(),
            actual,
            buffers: buffers(map),
            filter: string(map, "Filter").or_else(|| string(map, "Join Filter")),
            index_condition: string(map, "Index Cond"),
            removed_rows,
            spilled_bytes,
            needed_memory,
            heap_fetches: get("Heap Fetches"),
            details: details(map),
        });
        let processes = match map.get("Node Type").and_then(Value::as_str) {
            // Whoever gathers usually helps too.
            Some("Gather" | "Gather Merge") => {
                1. + get("Workers Launched")
                    .or(get("Workers Planned"))
                    .unwrap_or(0.)
            }
            _ => processes,
        };
        let mut below = Buffers::default();
        for child in list(map, "Plans").iter().filter_map(Value::as_object) {
            below = below.plus(&buffers(child).unwrap_or_default());
            self.node(child, Some(ix), depth + 1, processes);
        }
        let node = &mut self.nodes[ix];
        node.buffers = node.buffers.map(|buffers| buffers.without(&below));
    }
}

/// As `EXPLAIN` writes it without JSON.
fn kind(map: &Map<String, Value>) -> String {
    let text = |key: &str| map.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut kind = match text("Node Type") {
        "ModifyTable" => text("Operation").to_owned(),
        "Aggregate" => {
            let name = match text("Strategy") {
                "Hashed" => "HashAggregate",
                "Sorted" => "GroupAggregate",
                "Mixed" => "MixedAggregate",
                _ => "Aggregate",
            };
            match text("Partial Mode") {
                "Partial" => format!("Partial {name}"),
                "Finalize" => format!("Finalize {name}"),
                _ => name.to_owned(),
            }
        }
        node @ ("Hash Join" | "Merge Join" | "Nested Loop") => match text("Join Type") {
            "" | "Inner" => node.to_owned(),
            join => match node.strip_suffix(" Join") {
                Some(node) => format!("{node} {join} Join"),
                None => format!("{node} {join} Join"),
            },
        },
        "SetOp" => format!(
            "{} {}",
            if text("Strategy") == "Hashed" {
                "HashSetOp"
            } else {
                "SetOp"
            },
            text("Command")
        ),
        node => node.to_owned(),
    };
    if map.get("Parallel Aware") == Some(&Value::Bool(true)) {
        kind.insert_str(0, "Parallel ");
    }
    if text("Scan Direction") == "Backward" {
        kind.push_str(" Backward");
    }
    kind
}

fn buffers(map: &Map<String, Value>) -> Option<Buffers> {
    map.get("Shared Hit Blocks")?;
    let sum = |keys: [&str; 2]| keys.iter().filter_map(|key| number(map, key)).sum();
    Some(Buffers {
        hit: sum(["Shared Hit Blocks", "Local Hit Blocks"]),
        read: sum(["Shared Read Blocks", "Local Read Blocks"]),
        dirtied: sum(["Shared Dirtied Blocks", "Local Dirtied Blocks"]),
        written: sum(["Shared Written Blocks", "Local Written Blocks"]),
        temp_read: number(map, "Temp Read Blocks").unwrap_or_default(),
        temp_written: number(map, "Temp Written Blocks").unwrap_or_default(),
    })
}

/// Bytes on the disk, and a guess of the memory that would do instead.
fn spill(map: &Map<String, Value>) -> (Option<f64>, Option<f64>) {
    let get = |key: &str| number(map, key).unwrap_or_default();
    if map.get("Sort Space Type").and_then(Value::as_str) == Some("Disk") {
        let bytes = get("Sort Space Used") * 1024.;
        // In memory, rows take about two to three times the space.
        return (Some(bytes), Some(bytes * 2.5));
    }
    let batches = get("Hash Batches");
    if batches > 1. {
        let memory = get("Peak Memory Usage") * 1024.;
        let written = get("Temp Written Blocks") * BLOCK;
        return (
            Some(written.max(memory * (batches - 1.))),
            Some(memory * batches * 1.2),
        );
    }
    let disk = get("Disk Usage") * 1024.;
    if disk > 0. {
        return (
            Some(disk),
            Some((disk + get("Peak Memory Usage") * 1024.) * 2.),
        );
    }
    (None, None)
}

fn details(map: &Map<String, Value>) -> Vec<(String, String)> {
    let is_noise = |key: &str, value: &Value| {
        ELSEWHERE.contains(&key)
            || key.contains("Blocks")
            || key == "Workers"
            // Includes the steps below, which would be misread here.
            || key.contains("I/O")
            || (key.contains("Time") || key.starts_with("WAL")) && value.as_f64() == Some(0.)
    };
    let details = map.iter().filter(|(key, value)| !is_noise(key, value));
    let details = details.map(|(key, value)| (key.clone(), show(value)));
    // What the step gives to the next one is long, so it comes last.
    let output = map
        .get("Output")
        .map(|value| ("Output".to_owned(), show(value)));
    details.chain(output).collect()
}

/// Takes the time and cost of the steps below out of each step.
fn own_times(plan: &mut Plan) {
    let mut times: Vec<_> = plan
        .nodes
        .iter()
        .map(|node| {
            (
                node.actual.map_or(0., |actual| actual.time),
                node.total_cost,
            )
        })
        .collect();
    let whole = times.clone();
    for ix in 0..plan.nodes.len() {
        let node = &plan.nodes[ix];
        let Some(parent) = node.parent else {
            continue;
        };
        // The query of a CTE runs when its rows are first read, so its time is
        // part of the step that reads them, and not of the one it hangs on.
        let cte = node
            .subplan
            .as_deref()
            .and_then(|name| name.strip_prefix("CTE "));
        let reader = cte.and_then(|cte| {
            plan.nodes.iter().position(|node| {
                node.kind.ends_with("CTE Scan") && node.target.as_deref() == Some(cte)
            })
        });
        times[reader.unwrap_or(parent)].0 -= whole[ix].0;
        times[parent].1 -= match cte {
            // The cost of a scan of it leaves that of the query out.
            Some(_) => whole[ix].1,
            None => whole[ix].1 * loops_expected(&plan.nodes, parent, ix),
        };
    }
    for (node, (time, cost)) in plan.nodes.iter_mut().zip(times) {
        node.own_cost = cost.max(0.);
        if let Some(actual) = &mut node.actual {
            actual.own_time = time.max(0.);
        }
    }
}

/// How often a step is expected to run for its parent: the inner side of a
/// nested loop runs once for each row of the outer side.
fn loops_expected(nodes: &[PlanNode], parent: usize, child: usize) -> f64 {
    if !nodes[parent].kind.starts_with("Nested Loop") {
        return 1.;
    }
    let first = (parent + 1..child)
        .find(|ix| nodes[*ix].parent == Some(parent) && nodes[*ix].subplan.is_none());
    first.map_or(1., |outer| nodes[outer].estimated_rows.max(1.))
}

/// The form of the command line, which people paste to each other.
fn as_text(plan: &Plan) -> String {
    let mut out = String::new();
    for node in &plan.nodes {
        let indent = "  ".repeat(node.depth * 3);
        let inner = match node.depth {
            0 => String::new(),
            depth => "  ".repeat(depth * 3 - 2) + "  ",
        };
        if let Some(name) = &node.subplan {
            let _ = writeln!(out, "{inner}{name}");
        }
        let arrow = if node.depth > 0 { "->  " } else { "" };
        let _ = write!(out, "{inner}{arrow}{}", node.kind);
        if let Some(index) = &node.index {
            let word = if node.relation.is_some() {
                "using"
            } else {
                "on"
            };
            let _ = write!(out, " {word} {index}");
        }
        if let Some(relation) = &node.relation {
            let _ = write!(out, " on {relation}");
        } else if let (Some(target), None) = (&node.target, &node.index) {
            let _ = write!(out, " on {target}");
        }
        let plain = node.target.as_ref();
        if let Some(alias) = node.alias.as_ref().filter(|alias| Some(*alias) != plain) {
            let _ = write!(out, " {alias}");
        }
        let _ = write!(
            out,
            "  (cost={:.2}..{:.2} rows={} width={})",
            node.startup_cost, node.total_cost, node.estimated_rows, node.width
        );
        match &node.actual {
            Some(actual) if actual.is_skipped() => out.push_str(" (never executed)"),
            Some(actual) => {
                let _ = write!(
                    out,
                    " (actual time={:.3}..{:.3} rows={} loops={})",
                    actual.startup,
                    // As the server writes it: for one loop.
                    per_loop(plan, node, actual),
                    actual.rows,
                    actual.loops
                );
            }
            None => {}
        }
        out.push('\n');
        let mut line = |name: &str, value: &str| {
            let _ = writeln!(out, "{indent}  {name}: {value}");
        };
        let conditions = [
            ("Index Cond", &node.index_condition),
            ("Filter", &node.filter),
        ];
        for (name, value) in conditions {
            if let Some(value) = value {
                line(name, value);
            }
        }
        for (name, value) in &node.details {
            line(name, value);
        }
        if let Some(buffers) = node.buffers.filter(|buffers| !buffers.is_empty()) {
            let parts = [
                ("hit", buffers.hit),
                ("read", buffers.read),
                ("dirtied", buffers.dirtied),
                ("written", buffers.written),
                ("temp read", buffers.temp_read),
                ("temp written", buffers.temp_written),
            ];
            let parts: Vec<_> = parts
                .iter()
                .filter(|(_, blocks)| *blocks > 0.)
                .map(|(name, blocks)| format!("{name}={blocks}"))
                .collect();
            line("Buffers of this step", &parts.join(" "));
        }
    }
    for (name, value) in &plan.settings {
        let _ = writeln!(out, "Setting: {name} = {value}");
    }
    for (name, time, calls) in &plan.triggers {
        let _ = writeln!(out, "Trigger {name}: time={time:.3} calls={calls}");
    }
    if let Some(time) = plan.planning_time {
        let _ = writeln!(out, "Planning Time: {time:.3} ms");
    }
    if let Some(time) = plan.execution_time {
        let _ = writeln!(out, "Execution Time: {time:.3} ms");
    }
    out
}

fn per_loop(plan: &Plan, node: &PlanNode, actual: &Actual) -> f64 {
    let mut parent = node.parent;
    let mut processes: f64 = 1.;
    while let Some(ix) = parent {
        let above = &plan.nodes[ix];
        if above.kind.starts_with("Gather") {
            let workers = above
                .details
                .iter()
                .find(|(name, _)| name == "Workers Launched")
                .and_then(|(_, value)| value.parse::<f64>().ok());
            processes = 1. + workers.unwrap_or_default();
            break;
        }
        parent = above.parent;
    }
    actual.time / actual.loops * processes.min(actual.loops).max(1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANALYZE: ExplainOptions = ExplainOptions {
        analyze: true,
        generic: false,
    };

    #[test]
    fn builds_the_statement() {
        let build = |sql| statement(18, sql, ExplainOptions::default());
        let plain = "explain (format json, verbose, settings)\n";
        assert_eq!(build("select 1").unwrap(), format!("{plain}select 1"));
        for sql in [
            "explain select 1",
            "EXPLAIN analyze verbose select 1",
            "/* a */ explain (analyze, format json) select 1",
        ] {
            assert_eq!(build(sql).unwrap(), format!("{plain}select 1"), "{sql}");
        }
        assert_eq!(
            build("explain (select 1)").unwrap(),
            format!("{plain}(select 1)")
        );
        assert!(
            build("vacuum a")
                .unwrap_err()
                .message
                .starts_with("VACUUM has no plan")
        );
        assert!(build("-- nothing").is_err());
        assert!(build("explain").is_err());
        let analyze = statement(15, "delete from a", ANALYZE).unwrap();
        assert!(analyze.contains("analyze, buffers, wal"));
        let generic = ExplainOptions {
            generic: true,
            ..ExplainOptions::default()
        };
        assert!(statement(15, "select $1", generic).is_err());
        assert!(
            statement(16, "select $1", generic)
                .unwrap()
                .contains("generic_plan")
        );
    }

    const PLAN: &str = r#"[{"Plan": {"Node Type": "Gather", "Startup Cost": 0, "Total Cost": 100,
        "Plan Rows": 10, "Plan Width": 4, "Actual Startup Time": 1, "Actual Total Time": 20,
        "Actual Rows": 10, "Actual Loops": 1, "Workers Planned": 2, "Workers Launched": 1,
        "Shared Hit Blocks": 50, "Shared Read Blocks": 7, "Plans": [
        {"Node Type": "Aggregate", "Strategy": "Hashed", "Partial Mode": "Simple", "Total Cost": 5,
         "Subplan Name": "CTE c", "Parent Relationship": "InitPlan", "Actual Loops": 1,
         "Actual Total Time": 4, "Disk Usage": 1000, "Peak Memory Usage": 24},
        {"Node Type": "Hash Join", "Join Type": "Left", "Parent Relationship": "Outer",
         "Total Cost": 90, "Plan Rows": 5, "Actual Rows": 5.5, "Actual Loops": 2,
         "Actual Total Time": 18, "Shared Hit Blocks": 50, "Shared Read Blocks": 0, "Plans": [
         {"Node Type": "Seq Scan", "Parallel Aware": true, "Relation Name": "a", "Schema": "s",
          "Alias": "x", "Filter": "(x.b = 1)", "Rows Removed by Filter": 100, "Total Cost": 60,
          "Actual Loops": 2, "Actual Total Time": 10, "Actual Rows": 3, "Shared Hit Blocks": 40},
         {"Node Type": "CTE Scan", "CTE Name": "c", "Alias": "c", "Total Cost": 1,
          "Actual Loops": 2, "Actual Total Time": 5}]}]},
        "Planning Time": 0.5, "Execution Time": 21, "Settings": {"work_mem": "1MB"},
        "JIT": {"Timing": {"Total": 3}},
        "Triggers": [{"Trigger Name": "t", "Time": 1.5, "Calls": 2}]}]"#;

    #[test]
    fn reads_what_each_step_did_itself() {
        let plan = read(PLAN).unwrap();
        let titles: Vec<_> = plan.nodes.iter().map(PlanNode::title).collect();
        assert_eq!(
            titles,
            [
                "Gather",
                "HashAggregate",
                "Hash Left Join",
                "Parallel Seq Scan on a",
                "CTE Scan on c"
            ]
        );
        let own: Vec<_> = plan
            .nodes
            .iter()
            .map(|n| n.actual.unwrap().own_time)
            .collect();
        // Two processes worked at the same time, and the CTE ran in its scan.
        assert_eq!(own, [2., 4., 3., 10., 1.]);
        let scan = &plan.nodes[3];
        assert_eq!(scan.relation, Some(ObjectName::new("s", "a")));
        assert_eq!(scan.removed_rows, Some(200.));
        assert_eq!(scan.actual.unwrap().total_rows(), 6.);
        assert_eq!(plan.nodes[0].buffers.unwrap().read, 7.);
        assert_eq!(plan.nodes[2].buffers.unwrap().hit, 10.);
        assert_eq!(plan.nodes[1].spilled_bytes, Some(1024e3));
        assert_eq!(plan.compile_time, Some(3.));
        assert_eq!(plan.triggers, [("t".to_owned(), 1.5, 2.)]);
        assert!(plan.analyzed);
    }

    #[test]
    fn writes_it_as_the_command_line_does() {
        let text = read(PLAN).unwrap().text;
        assert!(text.contains("\n    ->  Hash Left Join  (cost=0.00..90.00 rows=5 width=0) (actual time=0.000..18.000 rows=5.5 loops=2)\n"), "{text}");
        assert!(
            text.contains("\n          ->  Parallel Seq Scan on s.a x  (cost"),
            "{text}"
        );
        assert!(text.contains("              Filter: (x.b = 1)\n"), "{text}");
        assert!(text.ends_with("Planning Time: 0.500 ms\nExecution Time: 21.000 ms\n"));
    }

    #[test]
    fn broken_plans_are_errors() {
        for text in ["", "[]", "{}", "[{\"Plan\": 1}]"] {
            assert!(read(text).is_err());
        }
    }
}
