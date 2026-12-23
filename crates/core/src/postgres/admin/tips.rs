//! What could make a plan faster. Every tip needs clear numbers behind it:
//! one that turns out to be wrong costs more trust than ten good ones earn.

use std::ops::Range;

use super::super::dialect::{PostgresDialect, RULES};
use crate::{
    admin::{Misjudged, Plan, PlanFacts, PlanNode, TableFacts, Tip, TipKind},
    dialect::{Dialect as _, TokenKind, tokens},
};

/// Below this many rows, reading a whole table is fine.
const MANY_ROWS: f64 = 10_000.;
/// An index pays if no more than this share of the rows is wanted.
const FEW: f64 = 0.1;

pub fn tips(plan: &Plan, facts: &PlanFacts) -> Vec<Tip> {
    let mut tips: Vec<Tip> = Vec::new();
    for ix in 0..plan.nodes.len() {
        if plan.nodes[ix]
            .actual
            .is_some_and(|actual| actual.is_skipped())
        {
            continue;
        }
        let index = missing_index(plan, ix, facts);
        let wasted = match index {
            None => wasted_rows(plan, ix),
            Some(_) => None,
        };
        let found = [
            index,
            wasted,
            wrong_estimate(plan, ix, facts),
            spill(plan, ix, facts),
            heap_fetches(plan, ix),
        ];
        for tip in found.into_iter().flatten() {
            // Every partition of a table would say the same.
            let is_known = |other: &Tip| match &tip.sql {
                Some(_) => other.sql == tip.sql,
                None => false,
            };
            if !tips.iter().any(is_known) {
                tips.push(tip);
            }
        }
    }
    tips.extend(compilation(plan));
    // The most expensive steps first.
    tips.sort_by(|a, b| {
        let share = |tip: &Tip| plan.share(tip.node);
        a.kind.cmp(&b.kind).then(share(b).total_cmp(&share(a)))
    });
    tips
}

fn count(number: f64) -> String {
    let digits = format!("{:.0}", number.max(0.));
    let mut out = String::new();
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn percent(share: f64) -> String {
    match share * 100. {
        ..0.1 => "less than 0.1%".to_owned(),
        share @ ..10. => format!("{share:.1}%"),
        share => format!("{share:.0}%"),
    }
}

/// The rows a scan read and kept, in all its loops.
fn scanned(node: &PlanNode, facts: Option<&TableFacts>) -> Option<(f64, f64)> {
    match node.actual {
        Some(actual) => {
            let kept = actual.total_rows();
            Some((kept + node.removed_rows?, kept))
        }
        None => Some((facts?.rows?, node.estimated_rows)),
    }
}

fn missing_index(plan: &Plan, ix: usize, facts: &PlanFacts) -> Option<Tip> {
    let node = &plan.nodes[ix];
    let relation = node.relation.as_ref()?;
    let is_whole = node.kind.ends_with("Seq Scan");
    let is_index = node.kind.contains("Index Scan") && node.index.is_some();
    let table = facts.table(relation)?;
    let filter = node.filter.as_deref()?;
    let (read, kept) = scanned(node, Some(table))?;
    let is_worth_it = read >= MANY_ROWS && kept <= read * FEW && plan.share(ix) >= 0.1;
    if !(is_whole || is_index && node.actual.is_some()) || !is_worth_it {
        return None;
    }
    let alias = node.alias.as_deref().unwrap_or(&relation.name);
    let mut keys = index_columns(filter, alias, &table.columns);
    if is_index {
        // An index that also covers the condition replaces the one in use.
        let condition = node.index_condition.as_deref()?;
        let used = index_columns(condition, alias, &table.columns);
        if used.is_empty() || used.iter().any(|key| key.is_range) || keys.is_empty() {
            return None;
        }
        keys.retain(|key| !used.contains(key));
        keys.splice(0..0, used);
    }
    let columns = in_order(keys)?;
    // The planner knows this index and had a reason not to use it.
    let is_there = |index: &Vec<String>| match is_index {
        true => index.starts_with(&columns),
        false => index.first() == columns.first(),
    };
    if table.indexes.iter().any(is_there) {
        return None;
    }
    let list = columns.join(", ");
    let (on, concurrently) = match &table.parent {
        // Not possible for a table with partitions.
        Some(parent) => (parent, ""),
        None => (relation, "concurrently "),
    };
    let on = PostgresDialect.qualified_name(&on.schema, &on.name);
    let quoted: Vec<_> = columns.iter().map(|column| quote_key(column)).collect();
    let loops = node.actual.map_or(1., |actual| actual.loops);
    let again = match loops {
        ..2. => String::new(),
        _ if is_index => String::new(),
        // Each worker reads its part once.
        _ if node.kind.starts_with("Parallel ") => String::new(),
        loops => format!(" It is read {} times.", count(loops)),
    };
    let measured = match node.actual {
        Some(_) if kept < 1. => format!("{} rows are read and none is needed.", count(read)),
        Some(_) => format!(
            "{} rows are read and only {} of them ({}) are needed.",
            count(read),
            count(kept),
            percent(kept / read)
        ),
        None => format!(
            "The whole table is read, about {} rows, for an expected {} of them.",
            count(read),
            count(kept)
        ),
    };
    let caveat = match table.parent {
        Some(_) => " It is created on all partitions, and blocks writing until it is done.",
        None => " Every write to the table then takes a little longer.",
    };
    Some(Tip {
        kind: TipKind::MissingIndex,
        node: ix,
        title: format!("Index {relation} on {list}"),
        why: format!(
            "{measured}{again} With an index on {list}, the condition {filter} finds them \
             directly.{caveat}"
        ),
        sql: Some(format!(
            "create index {concurrently}on {on} ({});",
            quoted.join(", ")
        )),
    })
}

fn quote_key(key: &str) -> String {
    match key.split_once('(') {
        Some((function, column)) => {
            let column = PostgresDialect.quote_identifier(column.trim_end_matches(')'));
            format!("{function}({column})")
        }
        None => PostgresDialect.quote_identifier(key),
    }
}

/// Something an index can be built on, and how it is compared.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    /// A column, or `lower(column)`.
    name: String,
    is_range: bool,
}

/// Columns that have to be equal come first, then a single range: an index
/// can't make use of more.
fn in_order(keys: Vec<Key>) -> Option<Vec<String>> {
    let mut columns: Vec<String> = Vec::new();
    let equal = keys.iter().filter(|key| !key.is_range).take(3);
    let range = keys.iter().find(|key| key.is_range);
    for key in equal.chain(range) {
        if !columns.contains(&key.name) {
            columns.push(key.name.clone());
        }
    }
    (!columns.is_empty()).then_some(columns)
}

/// Finds comparisons in a condition that an index on the table called `alias`
/// could answer. `OR` makes that impossible, so there are none then.
fn index_columns(condition: &str, alias: &str, columns: &[String]) -> Vec<Key> {
    let all: Vec<Range<usize>> = tokens(condition, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| token.range)
        .collect();
    let words: Vec<&str> = all.iter().map(|range| &condition[range.clone()]).collect();
    let Some(parts) = conjuncts(&words) else {
        return Vec::new();
    };
    let context = Context { alias, columns };
    let mut keys = Vec::new();
    for part in parts {
        if let Some(key) = context.comparison(part)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

/// Without parentheses around all of it.
fn unwrap<'a, 'b>(mut words: &'b [&'a str]) -> &'b [&'a str] {
    while let ["(", inner @ .., ")"] = words {
        let mut depth = 0_i32;
        let closes_early = inner.iter().any(|word| {
            depth += match *word {
                "(" => 1,
                ")" => -1,
                _ => 0,
            };
            depth < 0
        });
        if closes_early {
            break;
        }
        words = inner;
    }
    words
}

fn conjuncts<'a, 'b>(words: &'b [&'a str]) -> Option<Vec<&'b [&'a str]>> {
    let words = unwrap(words);
    let (mut depth, mut start, mut parts) = (0, 0, Vec::new());
    for (ix, word) in words.iter().enumerate() {
        match *word {
            "(" | "[" => depth += 1,
            ")" | "]" => depth -= 1,
            _ if depth > 0 => {}
            word if word.eq_ignore_ascii_case("or") => return None,
            word if word.eq_ignore_ascii_case("and") => {
                parts.push(&words[start..ix]);
                start = ix + 1;
            }
            _ => {}
        }
    }
    parts.push(&words[start..]);
    Some(parts)
}

struct Context<'a> {
    alias: &'a str,
    columns: &'a [String],
}

impl Context<'_> {
    fn comparison(&self, words: &[&str]) -> Option<Key> {
        let words = unwrap(words);
        let (mut depth, mut found) = (0, None);
        for (ix, word) in words.iter().enumerate() {
            match *word {
                "(" | "[" => depth += 1,
                ")" | "]" => depth -= 1,
                "=" | "<" | ">" if depth == 0 => {
                    found = Some(ix);
                    break;
                }
                _ => {}
            }
        }
        let start = found?;
        // `<=` and `>=` may come as two symbols, and so do operators that no
        // plain index answers, such as `<>`.
        let is_operator = |word: &&&str| word.chars().all(|c| "=<>~!@#%^&|?*+-/".contains(c));
        let before = words[..start].iter().rev().take_while(is_operator).count();
        let after = words[start..].iter().take_while(is_operator).count();
        let operator = words[start - before..start + after].concat();
        let is_range = match operator.as_str() {
            "=" => false,
            "<" | ">" | "<=" | ">=" => true,
            _ => return None,
        };
        let (left, right) = (&words[..start - before], &words[start + after..]);
        if right
            .first()
            .is_some_and(|word| word.eq_ignore_ascii_case("all"))
        {
            return None;
        }
        let is_array = right
            .first()
            .is_some_and(|word| word.eq_ignore_ascii_case("any"));
        let (name, other) = match self.key(left) {
            Some(name) => (name, right),
            None if !is_array => (self.key(right)?, left),
            None => return None,
        };
        // Comparing two columns of the same row needs all rows.
        (!self.mentions(other)).then_some(Key { name, is_range })
    }

    fn mentions(&self, words: &[&str]) -> bool {
        words
            .windows(3)
            .any(|words| words[1] == "." && plain(words[0]) == self.alias)
    }

    /// A column of the table, perhaps read as text, or `lower` of one.
    fn key(&self, words: &[&str]) -> Option<String> {
        let words = unwrap(words);
        match words {
            [alias, ".", column] => {
                let column = plain(column);
                let is_ours = plain(alias) == self.alias && self.columns.contains(&column);
                is_ours.then_some(column)
            }
            [column] => {
                let column = plain(column);
                self.columns.contains(&column).then_some(column)
            }
            // Text types are all compared as text.
            [inner @ .., "::", "text"] | [inner @ .., ":", ":", "text"] => self.key(inner),
            [function @ ("lower" | "upper"), "(", inner @ .., ")"] => {
                let column = self.key(inner)?;
                (!column.contains('(')).then(|| format!("{function}({column})"))
            }
            _ => None,
        }
    }
}

fn plain(name: &str) -> String {
    match name
        .strip_prefix('"')
        .and_then(|name| name.strip_suffix('"'))
    {
        Some(quoted) => quoted.replace("\"\"", "\""),
        None => name.to_owned(),
    }
}

fn wasted_rows(plan: &Plan, ix: usize) -> Option<Tip> {
    let node = &plan.nodes[ix];
    let actual = node.actual?;
    let (removed, kept) = (node.removed_rows?, actual.total_rows());
    let read = removed + kept;
    let is_bad = removed >= MANY_ROWS * 5. && kept <= read * 0.05 && plan.share(ix) >= 0.2;
    if !is_bad {
        return None;
    }
    let condition = node.filter.as_deref()?;
    let advice = match node.relation {
        Some(_) => {
            "No plain index fits this condition. Consider an index on the expression, a partial \
             index, or a trigram index for searches inside a text."
        }
        None => "Consider a condition that already picks fewer rows before this step.",
    };
    Some(Tip {
        kind: TipKind::WastedRows,
        node: ix,
        title: format!(
            "{} throws away {} of its rows",
            node.title(),
            percent(removed / read)
        ),
        why: format!(
            "{} rows are read and {} of them don't fit {condition}. {advice}",
            count(read),
            count(removed)
        ),
        sql: None,
    })
}

/// These only collect places in the table, some without counting them. The step
/// above reads the table and knows better.
fn is_bitmap(node: &PlanNode) -> bool {
    node.kind.contains("Bitmap") && !node.kind.contains("Heap")
}

/// Whether a step may have stopped early, so that few rows mean nothing.
fn may_stop_early(plan: &Plan, ix: usize) -> bool {
    let mut at = ix;
    while let Some(parent) = plan.nodes[at].parent {
        let above = &plan.nodes[parent];
        let kind = above.kind.trim_start_matches("Parallel ");
        let is_inner = plan
            .children(parent)
            .filter(|ix| plan.nodes[*ix].subplan.is_none())
            .nth(1)
            == Some(at);
        if kind == "Limit" || kind.starts_with("Merge ") || plan.nodes[at].subplan.is_some() {
            return true;
        }
        if is_inner && (kind.contains("Semi") || kind.contains("Anti")) {
            return true;
        }
        // These read everything before they return anything.
        if kind.starts_with("Sort") || kind == "Hash" || kind.contains("Aggregate") {
            return false;
        }
        at = parent;
    }
    false
}

fn wrong_estimate(plan: &Plan, ix: usize, facts: &PlanFacts) -> Option<Tip> {
    const WRONG: f64 = 10.;
    let node = &plan.nodes[ix];
    let actual = node.actual?;
    let misjudged = node.misjudged()?;
    let missed = (actual.rows - node.estimated_rows).abs() * actual.loops;
    let is_small = misjudged.factor() < WRONG || missed < 1_000.;
    if is_small || is_bitmap(node) || may_stop_early(plan, ix) {
        return None;
    }
    // The error only passes through here. The step it comes from has the tip.
    let is_from_below = plan.children(ix).any(|child| {
        let below = &plan.nodes[child];
        let is_wrong = |other: Misjudged| other.factor() >= WRONG / 2.;
        !is_bitmap(below) && below.misjudged().is_some_and(is_wrong)
    });
    if is_from_below {
        return None;
    }
    // Joins and groups are hard to guess. Without a table there is no remedy,
    // so it has to be bad enough to be worth knowing.
    let table = node.relation.as_ref().and_then(|name| facts.table(name));
    if table.is_none() && (misjudged.factor() < 100. || missed < MANY_ROWS) {
        return None;
    }
    let numbers = format!(
        "The planner expected {} rows and got {}.",
        count(node.estimated_rows * actual.loops),
        count(actual.total_rows())
    );
    let factor = match misjudged {
        Misjudged::More(factor) => format!("{} times more rows than expected", count(factor)),
        Misjudged::Fewer(factor) => format!("{} times fewer rows than expected", count(factor)),
    };
    let title = format!("{}: {factor}", node.title());
    let (advice, sql) = match table {
        Some(table) => {
            let name = PostgresDialect.qualified_name(&table.name.schema, &table.name.name);
            let rows = table.rows.unwrap_or_default().max(1.);
            let is_old = !table.is_analyzed || table.changed_rows >= rows * 0.1;
            let alias = node.alias.as_deref().unwrap_or(&table.name.name);
            let conditions = node.index_condition.iter().chain(&node.filter);
            let mut keys: Vec<_> = conditions
                .flat_map(|condition| index_columns(condition, alias, &table.columns))
                .collect();
            keys.retain(|key| !key.name.contains('('));
            keys.dedup_by(|a, b| a.name == b.name);
            match (is_old, keys.as_slice()) {
                (true, _) => {
                    let when = match table.is_analyzed {
                        true => format!(
                            "{} rows changed since its statistics were made",
                            count(table.changed_rows)
                        ),
                        false => "The table has no statistics yet".to_owned(),
                    };
                    (
                        format!("{when}. ANALYZE makes new ones."),
                        Some(format!("analyze {name};")),
                    )
                }
                (false, [first, second, ..]) => {
                    let columns =
                        [first, second].map(|key| PostgresDialect.quote_identifier(&key.name));
                    (
                        "The statistics are up to date, but they look at each column alone. If \
                         these columns depend on each other, extended statistics tell the planner."
                            .to_owned(),
                        Some(format!(
                            "create statistics on {} from {name};\nanalyze {name};",
                            columns.join(", ")
                        )),
                    )
                }
                _ => (
                    "The statistics are up to date, so the condition itself is hard to guess, for \
                     example because of a function or a rare value."
                        .to_owned(),
                    None,
                ),
            }
        }
        None => (
            "The tables below were judged well, so it is the way they are combined that is hard \
             to guess."
                .to_owned(),
            None,
        ),
    };
    Some(Tip {
        kind: TipKind::WrongEstimate,
        node: ix,
        title,
        why: format!("{numbers} Wrong numbers lead to the wrong kind of join or scan. {advice}"),
        sql,
    })
}

fn spill(plan: &Plan, ix: usize, facts: &PlanFacts) -> Option<Tip> {
    const MB: f64 = 1024. * 1024.;
    let node = &plan.nodes[ix];
    let spilled = node.spilled_bytes.filter(|bytes| *bytes >= MB)?;
    let needed = node.needed_memory?;
    // The next power of two that is enough.
    let megabytes = 2_f64.powf((needed / MB).max(1.).log2().ceil());
    let now = match facts.work_memory {
        Some(bytes) => format!(" It may use {:.0} MB (work_mem).", bytes / MB),
        None => String::new(),
    };
    let (advice, sql) = match megabytes <= 1024. {
        true => (
            format!(
                "About {megabytes:.0} MB would be enough. Set it only for the session that needs \
                 it: every sort and hash of every connection may take as much."
            ),
            Some(format!("set work_mem = '{megabytes:.0}MB';")),
        ),
        false => (
            "It would take more than 1 GB to avoid this. Reading fewer rows or columns, or an \
             index that already has the right order, helps more."
                .to_owned(),
            None,
        ),
    };
    Some(Tip {
        kind: TipKind::Spill,
        node: ix,
        title: format!("{} doesn't fit into memory", node.title()),
        why: format!("It wrote {:.0} MB to the disk.{now} {advice}", spilled / MB),
        sql,
    })
}

fn heap_fetches(plan: &Plan, ix: usize) -> Option<Tip> {
    let node = &plan.nodes[ix];
    let fetches = node.heap_fetches?;
    let rows = node.actual?.total_rows();
    if fetches < MANY_ROWS || fetches < rows * 0.3 || plan.share(ix) < 0.1 {
        return None;
    }
    let relation = node.relation.as_ref()?;
    let name = PostgresDialect.qualified_name(&relation.schema, &relation.name);
    Some(Tip {
        kind: TipKind::Vacuum,
        node: ix,
        title: format!("Vacuum {relation}"),
        why: format!(
            "The index has everything the query needs, but for {} rows the table was read \
             anyway, to see whether they are visible. After a vacuum the server knows that.",
            count(fetches)
        ),
        sql: Some(format!("vacuum {name};")),
    })
}

fn compilation(plan: &Plan) -> Option<Tip> {
    let (compile, all) = (plan.compile_time?, plan.execution_time?);
    (compile >= 100. && compile >= all * 0.5).then(|| Tip {
        kind: TipKind::Compilation,
        node: 0,
        title: "Compiling takes longer than running".into(),
        why: format!(
            "{compile:.0} of {all:.0} ms went into compiling expressions (JIT), which only pays for \
             much longer queries."
        ),
        sql: Some("set jit = off;".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{admin::Actual, catalog::ObjectName};

    fn columns() -> Vec<String> {
        ["a", "b", "c", "Odd Name"].map(str::to_owned).to_vec()
    }

    fn found(condition: &str) -> Vec<(String, bool)> {
        index_columns(condition, "t", &columns())
            .into_iter()
            .map(|key| (key.name, key.is_range))
            .collect()
    }

    fn key(name: &str, is_range: bool) -> (String, bool) {
        (name.to_owned(), is_range)
    }

    #[test]
    fn reads_conditions() {
        assert_eq!(found("(t.a = 1)"), [key("a", false)]);
        assert_eq!(
            found("((t.a >= 1) AND (t.a < 9) AND ((t.b)::text = 'x (y'::text))"),
            [key("a", true), key("b", false)]
        );
        assert_eq!(found("(t.\"Odd Name\" = $1)"), [key("Odd Name", false)]);
        assert_eq!(found("(lower(t.b) = 'x'::text)"), [key("lower(b)", false)]);
        assert_eq!(found("(o.id = t.c)"), [key("c", false)]);
        assert_eq!(found("(t.a = ANY ('{1,2}'::integer[]))"), [key("a", false)]);
        for none in [
            "((t.a = 1) OR (t.b = 2))",
            "(t.a <> 1)",
            "(t.b ~~ '%x%'::text)",
            "(t.a = t.b)",
            "((t.a)::numeric = 1.5)",
            "((t.a % 2) = 0)",
            "(f(t.a) = 1)",
            "(NOT t.a)",
            "(other.a = 1)",
            "",
        ] {
            assert!(found(none).is_empty(), "{none}: {:?}", found(none));
        }
    }

    fn scan(filter: &str, rows: f64, removed: f64) -> Plan {
        Plan {
            analyzed: true,
            nodes: vec![PlanNode {
                kind: "Seq Scan".into(),
                target: Some("t".into()),
                relation: Some(ObjectName::new("s", "t")),
                alias: Some("t".into()),
                estimated_rows: rows,
                filter: Some(filter.into()),
                removed_rows: Some(removed),
                actual: Some(Actual {
                    rows,
                    loops: 1.,
                    own_time: 5.,
                    time: 5.,
                    startup: 0.,
                }),
                ..PlanNode::default()
            }],
            ..Plan::default()
        }
    }

    fn facts() -> PlanFacts {
        PlanFacts {
            tables: vec![TableFacts {
                name: ObjectName::new("s", "t"),
                rows: Some(100_000.),
                columns: columns(),
                is_analyzed: true,
                ..TableFacts::default()
            }],
            work_memory: Some(4. * 1024. * 1024.),
        }
    }

    #[test]
    fn suggests_an_index() {
        let plan = scan("((t.b > 5) AND (t.\"Odd Name\" = 1))", 10., 99_990.);
        let found = tips(&plan, &facts());
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].sql.as_deref(),
            Some("create index concurrently on \"s\".\"t\" (\"Odd Name\", \"b\");")
        );
        assert!(
            found[0].why.contains("100,000 rows are read and only 10"),
            "{}",
            found[0].why
        );
        let mut partition = facts();
        partition.tables[0].parent = Some(ObjectName::new("s", "all"));
        let sql = tips(&plan, &partition)[0].sql.clone().unwrap();
        assert!(sql.starts_with("create index on \"s\".\"all\""));
    }

    #[test]
    fn stays_silent_without_a_reason() {
        // Small, or most rows are needed.
        assert!(tips(&scan("(t.a = 1)", 1., 900.), &facts()).is_empty());
        assert!(tips(&scan("(t.a = 1)", 50_000., 50_000.), &facts()).is_empty());
        // The planner didn't want the index that is there.
        let mut known = facts();
        known.tables[0].indexes = vec![vec!["a".into(), "b".into()]];
        assert!(tips(&scan("(t.a = 1)", 1_000., 20_000.), &known).is_empty());
        // Nothing is known about the table.
        assert!(tips(&scan("(t.a = 1)", 1_000., 20_000.), &PlanFacts::default()).is_empty());
    }

    #[test]
    fn conditions_no_index_fits() {
        let found = tips(&scan("(t.b ~~ '%x%'::text)", 10., 99_990.), &facts());
        assert_eq!(found[0].kind, TipKind::WastedRows);
        assert!(found[0].sql.is_none());
    }

    #[test]
    fn wrong_estimates_have_a_reason() {
        let mut plan = scan("((t.a = 1) AND (t.b = 1))", 50_000., 0.);
        plan.nodes[0].estimated_rows = 100.;
        let tip = &tips(&plan, &facts())[0];
        assert!(tip.title.contains("500 times more"), "{}", tip.title);
        assert!(
            tip.sql
                .as_ref()
                .unwrap()
                .starts_with("create statistics on \"a\", \"b\"")
        );
        let mut old = facts();
        old.tables[0].is_analyzed = false;
        assert_eq!(
            tips(&plan, &old)[0].sql.as_deref(),
            Some("analyze \"s\".\"t\";")
        );
        // A limit stops the scan before it has all rows.
        let mut below = plan.nodes[0].clone();
        (below.parent, below.depth, below.estimated_rows) = (Some(0), 1, 5e7);
        plan.nodes = vec![
            PlanNode {
                kind: "Limit".into(),
                actual: below.actual,
                estimated_rows: 50_000.,
                ..PlanNode::default()
            },
            below,
        ];
        assert!(tips(&plan, &facts()).is_empty());
    }

    #[test]
    fn memory_for_what_spilled() {
        let mut plan = scan("(t.a = 1)", 1_000., 0.);
        plan.nodes[0].kind = "Sort".into();
        plan.nodes[0].spilled_bytes = Some(20e6);
        plan.nodes[0].needed_memory = Some(50e6);
        let found = tips(&plan, &facts());
        assert_eq!(found[0].sql.as_deref(), Some("set work_mem = '64MB';"));
        plan.nodes[0].needed_memory = Some(5e9);
        assert_eq!(tips(&plan, &facts())[0].sql, None);
    }

    #[test]
    fn a_vacuum_for_scans_of_only_an_index() {
        let mut plan = scan("", 50_000., 0.);
        plan.nodes[0].kind = "Index Only Scan".into();
        plan.nodes[0].filter = None;
        plan.nodes[0].removed_rows = None;
        plan.nodes[0].heap_fetches = Some(40_000.);
        let found = tips(&plan, &facts());
        assert_eq!(found[0].kind, TipKind::Vacuum);
        assert_eq!(found[0].sql.as_deref(), Some(r#"vacuum "s"."t";"#));
        plan.nodes[0].heap_fetches = Some(100.);
        assert!(tips(&plan, &facts()).is_empty());
    }

    #[test]
    fn compiling_that_does_not_pay() {
        let mut plan = scan("", 10., 0.);
        plan.execution_time = Some(300.);
        plan.compile_time = Some(200.);
        assert_eq!(tips(&plan, &facts())[0].kind, TipKind::Compilation);
        plan.execution_time = Some(5_000.);
        assert!(tips(&plan, &facts()).is_empty());
    }

    #[test]
    fn workers_do_not_read_a_table_several_times() {
        let mut plan = scan("(t.a = 1)", 0., 20_000.);
        plan.nodes[0].actual.as_mut().unwrap().loops = 3.;
        assert!(tips(&plan, &facts())[0].why.contains("read 3 times"));
        plan.nodes[0].kind = "Parallel Seq Scan".into();
        assert!(!tips(&plan, &facts())[0].why.contains("times"));
    }
}
