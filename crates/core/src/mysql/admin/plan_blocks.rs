//! Reads the plans that are made of query blocks: those of MariaDB, and the
//! older form of MySQL, which it still has for changes of a single table.

use serde_json::{Map, Value};

use super::explain::as_text;
use crate::{
    admin::{Actual, Buffers, Plan, PlanNode},
    catalog::ObjectName,
};

pub fn read(top: &Map<String, Value>) -> Option<Plan> {
    let mut reader = Reader {
        nodes: Vec::new(),
        operations: Vec::new(),
        // Only MariaDB measures in this form.
        analyzed: top.contains_key("query_optimization"),
    };
    let block = top.get("query_block")?.as_object()?;
    reader.block(block, None, 0);
    let mut plan = Plan {
        analyzed: reader.analyzed,
        planning_time: top
            .get("query_optimization")
            .and_then(|it| number(it.as_object()?, "r_total_time_ms")),
        nodes: reader.nodes,
        blocks: "Pages of InnoDB",
        ..Plan::default()
    };
    if plan.analyzed {
        let root = &mut plan.nodes[0];
        if number(block, "r_total_time_ms").is_none() && !block.contains_key("union_result") {
            root.details.push((
                "Measured".into(),
                "Nothing: the server has no numbers for this statement".into(),
            ));
        } else {
            plan.execution_time = root.actual.map(|actual| actual.time);
        }
    }
    plan.text = as_text(&plan, &reader.operations);
    Some(plan)
}

struct Reader {
    nodes: Vec<PlanNode>,
    operations: Vec<String>,
    analyzed: bool,
}

/// MySQL writes some numbers as text.
fn number(map: &Map<String, Value>, key: &str) -> Option<f64> {
    match map.get(key)? {
        Value::String(text) => text.parse().ok(),
        other => other.as_f64(),
    }
}

fn string(map: &Map<String, Value>, key: &str) -> Option<String> {
    Some(map.get(key)?.as_str()?.to_owned())
}

fn is_yes(map: &Map<String, Value>, key: &str) -> bool {
    match map.get(key) {
        Some(Value::Bool(yes)) => *yes,
        Some(other) => other.as_f64() == Some(1.),
        None => false,
    }
}

fn show(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(all) => all.iter().map(show).collect::<Vec<_>>().join(", "),
        Value::Bool(yes) => (if *yes { "yes" } else { "no" }).to_owned(),
        other => other.to_string(),
    }
}

/// What a step passes on to the one above: rows for each loop, and all time.
#[derive(Clone, Copy, Default)]
struct Below {
    rows: f64,
    cost: f64,
    actual_rows: f64,
    loops: f64,
    time: f64,
}

impl Below {
    fn and(self, other: Self) -> Self {
        Self {
            rows: self.rows + other.rows,
            cost: self.cost + other.cost,
            actual_rows: self.actual_rows + other.actual_rows,
            loops: self.loops.max(other.loops),
            time: self.time + other.time,
        }
    }
}

impl Reader {
    fn add(&mut self, parent: Option<usize>, depth: usize, kind: &str) -> usize {
        self.nodes.push(PlanNode {
            parent,
            depth,
            kind: kind.to_owned(),
            // Only tables have one, and what follows from them.
            has_no_estimate: true,
            ..PlanNode::default()
        });
        self.operations.push(kind.to_owned());
        self.nodes.len() - 1
    }

    fn detail(&mut self, ix: usize, name: &str, value: String) {
        self.nodes[ix].details.push((name.to_owned(), value));
    }

    /// Fills in the numbers of a step, once those below it are known. Without
    /// a time of its own, it took none.
    fn close(&mut self, ix: usize, below: Below, own_cost: f64, own_time: f64) -> Below {
        let out = Below {
            cost: below.cost + own_cost,
            time: below.time + own_time,
            ..below
        };
        let node = &mut self.nodes[ix];
        node.estimated_rows = out.rows;
        node.total_cost = out.cost;
        node.own_cost = own_cost;
        node.actual = self.analyzed.then_some(Actual {
            rows: out.actual_rows,
            loops: out.loops,
            time: out.time,
            own_time,
            startup: 0.,
        });
        out
    }

    fn block(&mut self, map: &Map<String, Value>, parent: Option<usize>, depth: usize) -> Below {
        let ix = self.add(parent, depth, "Query");
        if let Some(id) = number(map, "select_id") {
            self.nodes[ix].kind = format!("Query #{id}");
            self.operations[ix].clone_from(&self.nodes[ix].kind);
        }
        self.nodes[ix].filter = string(map, "having_condition");
        let mut below = self.content(map, ix, depth + 1);
        if self.analyzed {
            below.loops = number(map, "r_loops").unwrap_or(below.loops.max(1.));
        }
        let cost = map
            .get("cost_info")
            .and_then(|it| number(it.as_object()?, "query_cost"))
            .or_else(|| number(map, "cost"))
            .unwrap_or_default();
        let time = number(map, "r_total_time_ms").unwrap_or_default();
        self.close(
            ix,
            below,
            (cost - below.cost).max(0.),
            (time - below.time).max(0.),
        )
    }

    /// Everything inside of a block or of a step, which can be further steps.
    fn content(&mut self, map: &Map<String, Value>, parent: usize, depth: usize) -> Below {
        let mut all = Below::default();
        let mut subqueries = Below::default();
        for (key, value) in map {
            let below = match (key.as_str(), value) {
                ("nested_loop", Value::Array(tables)) => self.nested(tables, parent, depth),
                ("table", Value::Object(table)) => self.table(table, parent, depth),
                ("query_specifications", Value::Array(all)) => {
                    let mut rows = Below::default();
                    for one in all.iter().filter_map(Value::as_object) {
                        rows = rows.and(self.content(one, parent, depth));
                    }
                    rows
                }
                ("query_block", Value::Object(block)) => self.block(block, Some(parent), depth),
                ("sorts", _) => continue,
                (key, Value::Array(all)) if key.ends_with("subqueries") => {
                    for one in all.iter().filter_map(Value::as_object) {
                        let first = self.nodes.len();
                        let below = self.content(one, parent, depth);
                        subqueries = subqueries.and(below);
                        if let Some(node) = self.nodes.get_mut(first) {
                            node.subplan = Some("Subquery".into());
                        }
                    }
                    continue;
                }
                (key, Value::Object(inner)) => match step(key, inner) {
                    Some(kind) => self.step(key, kind, inner, parent, depth),
                    None => self.content(inner, parent, depth),
                },
                _ => continue,
            };
            all = all.and(below);
        }
        Below {
            cost: all.cost + subqueries.cost,
            time: all.time + subqueries.time,
            ..all
        }
    }

    fn step(
        &mut self,
        key: &str,
        kind: &str,
        map: &Map<String, Value>,
        parent: usize,
        depth: usize,
    ) -> Below {
        let ix = self.add(Some(parent), depth, kind);
        if let Some(key) = string(map, "sort_key") {
            self.operations[ix] = format!("{kind}: {key}");
            self.detail(ix, "By", key);
        }
        if let Some(sorts) = map.get("sorts").and_then(Value::as_array) {
            let keys: Vec<_> = sorts
                .iter()
                .filter_map(|sort| {
                    Some(sort.get("filesort")?.get("sort_key")?.as_str()?.to_owned())
                })
                .collect();
            self.detail(ix, "Sorted by", keys.join("; "));
        }
        if is_yes(map, "using_temporary_table") {
            self.detail(ix, "Temporary table", "yes".into());
        }
        for (key, name) in [
            ("r_buffer_size", "Memory used"),
            ("r_limit", "At most"),
            ("r_sort_mode", "Sorted as"),
            ("r_strategy", "How"),
            ("state", "State"),
            ("buffer_size", "Buffer"),
            ("join_type", "Kind"),
            ("r_hit_ratio", "Found in the cache (%)"),
        ] {
            if let Some(value) = map.get(key) {
                self.detail(ix, name, show(value));
            }
        }
        // Sorted in parts that are merged in files.
        if let Some(passes) = number(map, "r_sort_passes").filter(|passes| *passes > 0.) {
            self.detail(ix, "Merges in files", passes.to_string());
            // Each of them takes seven parts, which are as large as the memory.
            let memory = string(map, "r_buffer_size").and_then(|size| bytes(&size));
            self.nodes[ix].needed_memory = memory.map(|memory| memory * 7. * passes);
        }
        let mut below = self.content(map, ix, depth + 1);
        if let Some(rows) = number(map, "r_output_rows") {
            below.actual_rows = rows;
        }
        let get = |key: &str| number(map, key).unwrap_or_default();
        // Rows are compared with all those in the buffer at once, but counted
        // as if it was one after the other.
        if let Some(rows) = number(map, "r_effective_rows") {
            let kept = number(map, "r_filtered").unwrap_or(100.) / 100.;
            below.loops = get("r_loops");
            below.actual_rows = rows * kept;
            self.nodes[ix].removed_rows = Some(rows * (1. - kept) * below.loops);
        }
        self.nodes[ix].filter = string(map, "attached_condition");
        let time = match key {
            "block-nl-join" => get("r_unpack_time_ms") + get("r_other_time_ms"),
            _ => get("r_total_time_ms"),
        };
        // The table counts the time of its sort as its own too.
        if key == "filesort"
            && map.contains_key("table")
            && let Some(node) = self.nodes.get_mut(ix + 1)
            && let Some(actual) = &mut node.actual
        {
            let twice = time.min(actual.own_time);
            actual.own_time -= twice;
            actual.time -= twice;
            below.time -= twice;
        }
        self.close(ix, below, 0., time)
    }

    /// The tables of a join, in the order they are read.
    fn nested(&mut self, tables: &[Value], parent: usize, depth: usize) -> Below {
        let tables: Vec<_> = tables.iter().filter_map(Value::as_object).collect();
        if let [table] = tables.as_slice() {
            return self.content(table, parent, depth);
        }
        let ix = self.add(Some(parent), depth, "Nested loop");
        let mut out = Below {
            rows: 1.,
            actual_rows: 1.,
            ..Below::default()
        };
        for (place, table) in tables.iter().enumerate() {
            let below = self.content(table, ix, depth + 1);
            out.cost += below.cost;
            out.time += below.time;
            if place == 0 {
                out.loops = below.loops;
            }
            // MySQL counts the rows itself, those of MariaDB have to be
            // multiplied.
            out.rows = match produced(table) {
                Some(rows) => rows,
                None => out.rows * below.rows,
            };
            let is_skipped = below.loops == 0.;
            out.actual_rows *= if is_skipped { 0. } else { below.actual_rows };
        }
        self.nodes[ix].has_no_estimate = false;
        self.close(ix, out, 0., 0.)
    }

    fn table(&mut self, map: &Map<String, Value>, parent: usize, depth: usize) -> Below {
        if let Some(message) = string(map, "message") {
            let ix = self.add(Some(parent), depth, &message);
            let below = Below {
                loops: 1.,
                ..Below::default()
            };
            return self.close(ix, below, 0., 0.);
        }
        let access = string(map, "access_type").unwrap_or_default();
        let change = ["insert", "replace", "update", "delete"]
            .into_iter()
            .find(|key| is_yes(map, key));
        let kind = match change {
            Some("insert") => "Insert into".to_owned(),
            Some("replace") => "Replace into".to_owned(),
            _ => access_name(&access),
        };
        let ix = self.add(Some(parent), depth, &kind);
        let name = string(map, "table_name").unwrap_or_default();
        let index = string(map, "key");
        let mut operation = format!("{kind} on {name}");
        if let Some(index) = &index {
            operation.push_str(&format!(" using {index}"));
        }
        self.operations[ix] = operation.replace(" into on ", " into ");
        let keys = map.get("ref").map(show);
        let parts = map.get("used_key_parts").map(show);
        let condition = match (parts, keys) {
            (Some(parts), Some(keys)) => Some(format!("{parts} = {keys}")),
            (parts, None) if access == "range" => string(map, "index_condition").or(parts),
            _ => None,
        };
        let node = &mut self.nodes[ix];
        node.has_no_estimate = false;
        // `<derived2>` is the result of another query.
        node.relation =
            (!name.starts_with('<') && !name.is_empty()).then(|| ObjectName::new("", name.clone()));
        node.target = Some(name);
        node.index = index;
        node.index_condition = condition;
        node.filter = string(map, "attached_condition");
        if let Some(change) = change.filter(|change| ["update", "delete"].contains(change)) {
            self.detail(ix, "Then", format!("{change}s the rows"));
        }
        for (key, name) in [
            ("possible_keys", "Indexes that could help"),
            ("index_condition", "Checked in the index"),
            ("using_join_buffer", "Buffer"),
            ("rowid_filter", "Filter by rows"),
            ("used_columns", "Columns"),
        ] {
            if let Some(value) = map.get(key).filter(|value| !value.is_object()) {
                self.detail(ix, name, show(value));
            }
        }
        if is_yes(map, "using_index") {
            self.detail(ix, "Reads only the index", "yes".into());
        }

        let filtered = number(map, "filtered").unwrap_or(100.) / 100.;
        let read = number(map, "rows").or_else(|| number(map, "rows_examined_per_scan"));
        let costs = map.get("cost_info").and_then(Value::as_object);
        let own_cost = match costs {
            Some(costs) => {
                let part = |key| number(costs, key).unwrap_or_default();
                part("read_cost") + part("eval_cost")
            }
            None => number(map, "cost").unwrap_or_default(),
        };
        // What a derived table is made of.
        let inner = self.content(map, ix, depth + 1);
        let loops = match number(map, "r_loops") {
            Some(loops) => loops,
            None if map.contains_key("r_rows") => 1.,
            None => 0.,
        };
        let actual_read = number(map, "r_rows").unwrap_or_default();
        let kept = number(map, "r_filtered").unwrap_or(100.) / 100.;
        if self.analyzed && loops > 0. && self.nodes[ix].filter.is_some() {
            self.nodes[ix].removed_rows = Some(actual_read * (1. - kept) * loops);
        }
        if let Some(pages) = map.get("r_engine_stats").and_then(Value::as_object) {
            let get = |key: &str| number(pages, key).unwrap_or_default();
            let read = get("pages_read_count");
            self.nodes[ix].buffers = Some(Buffers {
                hit: (get("pages_accessed") - read).max(0.),
                read,
                dirtied: get("pages_updated"),
                ..Buffers::default()
            });
        }
        let time = |key: &str| number(map, key).unwrap_or_default();
        let below = Below {
            rows: read.unwrap_or_default() * filtered,
            cost: inner.cost,
            actual_rows: actual_read * kept,
            loops,
            time: inner.time,
        };
        let own_time = time("r_table_time_ms") + time("r_other_time_ms");
        self.close(ix, below, own_cost, own_time)
    }
}

/// `31KiB`
fn bytes(size: &str) -> Option<f64> {
    let at = size.find(|c: char| c.is_alphabetic()).unwrap_or(size.len());
    let (number, unit) = size.split_at(at);
    let factor = match unit {
        "KiB" => 1024.,
        "MiB" => 1024. * 1024.,
        "GiB" => 1024. * 1024. * 1024.,
        _ => 1.,
    };
    Some(number.trim().parse::<f64>().ok()? * factor)
}

/// Rows after a table was joined, as MySQL counts them.
fn produced(map: &Map<String, Value>) -> Option<f64> {
    map.values()
        .filter_map(Value::as_object)
        .find_map(|table| number(table, "rows_produced_per_join"))
}

/// What a part of a block does, if it is worth a step.
fn step(key: &str, map: &Map<String, Value>) -> Option<&'static str> {
    Some(match key {
        "filesort" => "Sort",
        "ordering_operation" if is_yes(map, "using_filesort") => "Sort",
        "ordering_operation" => "Order by an index",
        "grouping_operation" => "Group",
        "duplicates_removal" => "Remove duplicates",
        "temporary_table" | "buffer_result" => "Temporary table",
        "window_functions_computation" | "windowing" => "Window functions",
        "union_result" | "intersect_result" | "except_result" | "unary_result" => "Append",
        "materialization" | "materialized_from_subquery" => "Materialize",
        "subquery_cache" | "expression_cache" => "Cache of a subquery",
        "block-nl-join" => "With a join buffer",
        "duplicates_weedout" => "Remove duplicates",
        _ => return None,
    })
}

fn access_name(access: &str) -> String {
    match access {
        "ALL" => "Table scan",
        "index" => "Index scan",
        "range" => "Index range scan",
        "ref" | "ref_or_null" => "Index lookup",
        "eq_ref" => "Single-row index lookup",
        "const" | "system" => "Constant row",
        "fulltext" => "Full-text index lookup",
        "index_merge" => "Several indexes",
        "unique_subquery" | "index_subquery" => "Index lookup for a subquery",
        "" => "Table",
        other if other.starts_with("hash_") => "Hash lookup",
        other => return other.to_owned(),
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(text: &str) -> Plan {
        let value: Value = serde_json::from_str(text).unwrap();
        read(value.as_object().unwrap()).unwrap()
    }

    fn titles(plan: &Plan) -> Vec<(usize, String)> {
        let nodes = plan.nodes.iter();
        nodes.map(|node| (node.depth, node.title())).collect()
    }

    #[test]
    fn measured_by_mariadb() {
        let plan = plan(
            r#"{"query_optimization": {"r_total_time_ms": 0.5},
            "query_block": {"select_id": 1, "cost": 30, "r_loops": 1, "r_total_time_ms": 20,
              "filesort": {"sort_key": "i.a", "r_total_time_ms": 2, "r_output_rows": 40,
                "temporary_table": {"nested_loop": [
                  {"table": {"table_name": "o", "access_type": "ALL", "r_loops": 1, "rows": 100,
                    "r_rows": 200, "cost": 10, "filtered": 50, "r_filtered": 10,
                    "r_table_time_ms": 5, "r_other_time_ms": 1, "attached_condition": "o.b = 5",
                    "r_engine_stats": {"pages_accessed": 7, "pages_read_count": 3}}},
                  {"table": {"table_name": "i", "access_type": "ref", "key": "k", "ref": ["o.id"],
                    "used_key_parts": ["o_id"], "r_loops": 20, "rows": 3, "r_rows": 2, "cost": 20,
                    "filtered": 100, "r_table_time_ms": 4, "r_other_time_ms": 1}}]}},
              "subqueries": [{"query_block": {"select_id": 2, "r_loops": 1, "r_total_time_ms": 3,
                "table": {"message": "Impossible"}}}]}}"#,
        );
        let expected = [
            (0, "Query #1"),
            (1, "Sort"),
            (2, "Temporary table"),
            (3, "Nested loop"),
            (4, "Table scan on o"),
            (4, "Index lookup on i"),
            (1, "Query #2"),
            (2, "Impossible"),
        ];
        assert_eq!(titles(&plan), expected.map(|(d, it)| (d, it.to_owned())));
        assert_eq!(plan.planning_time, Some(0.5));
        assert_eq!(plan.execution_time, Some(20.));
        let own: Vec<_> = plan
            .nodes
            .iter()
            .map(|node| node.actual.unwrap().own_time)
            .collect();
        assert_eq!(own, [4., 2., 0., 0., 6., 5., 3., 0.]);
        let (join, scan) = (&plan.nodes[3], &plan.nodes[4]);
        assert_eq!(join.estimated_rows, 150.);
        assert_eq!(join.actual.unwrap().rows, 40.);
        assert_eq!(scan.removed_rows, Some(180.));
        assert_eq!(scan.buffers.unwrap().hit, 4.);
        assert_eq!(
            plan.nodes[5].index_condition.as_deref(),
            Some("o_id = o.id")
        );
        assert_eq!(plan.nodes[6].subplan.as_deref(), Some("Subquery"));
        assert!(
            plan.text.contains("            -> Nested loop"),
            "{}",
            plan.text
        );
    }

    #[test]
    fn older_plans_of_mysql() {
        let plan = plan(
            r#"{"query_block": {"select_id": 1, "table": {"update": true, "table_name": "orders",
            "access_type": "index", "key": "PRIMARY", "used_key_parts": ["id"],
            "rows_examined_per_scan": 57151, "filtered": "100.00",
            "attached_condition": "(`shop`.`orders`.`total` = 5.00)"}}}"#,
        );
        assert!(!plan.analyzed);
        assert_eq!(plan.nodes[1].title(), "Index scan on orders");
        assert_eq!(plan.nodes[1].estimated_rows, 57151.);
        assert_eq!(plan.nodes[1].details[0].1, "updates the rows");
    }
}
