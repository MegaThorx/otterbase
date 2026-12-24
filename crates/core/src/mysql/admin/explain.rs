//! Asking for plans. Both servers can write them in several forms, of which
//! this asks for the one that says the most.

use std::fmt::Write as _;

use super::{
    super::{
        dialect::{MySqlDialect, RULES},
        introspect::Version,
    },
    if_allowed, literal, plan_blocks, plan_tree,
};
use crate::{
    QueryError, ServerInfo, Session, TransactionState,
    admin::{ExplainOptions, Measuring, Plan, PlanFacts, PlanNode, TableFacts},
    catalog::ObjectName,
    dialect::{TokenKind, tokens},
    sql::analysis::{SourceKind, analyze},
};

/// What the tree says for statements that it has no form for.
pub const NO_TREE: &str = "<not executable by iterator executor>";

/// The tree as JSON, which also has the names of the tables.
const TREE_AS_JSON: (u32, u32, u32) = (8, 3, 0);

fn has_tree_as_json(version: Version) -> bool {
    !version.is_maria && version.number >= TREE_AS_JSON
}

pub fn statement(
    server: &ServerInfo,
    sql: &str,
    options: ExplainOptions,
) -> Result<String, QueryError> {
    let sql = without_explain(sql)?;
    let verb = verb(sql);
    let is_known = matches!(
        verb.as_str(),
        "select" | "table" | "values" | "insert" | "replace" | "update" | "delete"
    );
    if !is_known {
        return Err(QueryError::new(match verb.is_empty() {
            true => "There is no statement here.".to_owned(),
            false => format!(
                "{} has no plan. Only queries and statements that change rows have one.",
                verb.to_uppercase()
            ),
        }));
    }
    let version = Version::of(server);
    // Those that change a single table are only known to the older form.
    let changes_rows = matches!(verb.as_str(), "update" | "delete");
    let explain = match (version.is_maria, options.analyze) {
        (true, false) => "explain format=json",
        (true, true) => "analyze format=json",
        (false, true) if version.number < (8, 0, 18) => {
            return Err(QueryError::new(
                "MySQL can only measure a statement from version 8.0.18 on. Its plan can be shown \
                 without running it.",
            ));
        }
        (false, true) if has_tree_as_json(version) => "explain analyze format=json",
        (false, true) => "explain analyze",
        (false, false) if changes_rows || has_tree_as_json(version) => "explain format=json",
        (false, false) => "explain format=tree",
    };
    Ok(format!("{explain}\n{sql}"))
}

/// What has to be set before the statement, and what undoes it.
pub fn settings(server: &ServerInfo, statement: &str) -> Option<[&'static str; 2]> {
    if !has_tree_as_json(Version::of(server)) {
        return None;
    }
    let sql = without_explain(statement).unwrap_or(statement);
    let is_analyzed = words(statement)
        .nth(1)
        .is_some_and(|(_, word)| word.eq_ignore_ascii_case("analyze"));
    let is_change = matches!(verb(sql).as_str(), "update" | "delete");
    Some([
        match is_change && !is_analyzed {
            true => "set session explain_json_format_version = 1",
            false => "set session explain_json_format_version = 2",
        },
        "set session explain_json_format_version = default",
    ])
}

fn words(sql: &str) -> impl Iterator<Item = (usize, &str)> {
    tokens(sql, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| (token.range.start, &sql[token.range]))
}

/// What a statement does, also behind `with`.
fn verb(sql: &str) -> String {
    let mut depth = 0;
    let mut is_with = false;
    for (_, word) in words(sql) {
        let word = word.to_lowercase();
        match word.as_str() {
            // A query can stand in parentheses.
            "(" if !is_with => {}
            "(" => depth += 1,
            ")" => depth -= 1,
            _ if depth > 0 => {}
            "with" => is_with = true,
            "select" | "table" | "values" | "insert" | "replace" | "update" | "delete" => {
                return word;
            }
            _ if is_with => {}
            _ => return word,
        }
    }
    String::new()
}

/// The statement itself, if the user already wrote `EXPLAIN` before it.
fn without_explain(sql: &str) -> Result<&str, QueryError> {
    let all: Vec<_> = words(sql).collect();
    let is = |ix: usize, names: &[&str]| {
        all.get(ix)
            .is_some_and(|(_, word)| names.iter().any(|name| word.eq_ignore_ascii_case(name)))
    };
    let mut ix = match () {
        () if is(0, &["explain", "describe", "desc"]) => 1,
        // `analyze table` isn't about a plan.
        () if is(0, &["analyze"]) && !is(1, &["table", "local", "no_write_to_binlog"]) => 1,
        () => return Ok(sql),
    };
    loop {
        if is(ix, &["analyze", "extended", "partitions"]) {
            ix += 1;
        } else if is(ix, &["format"]) && is(ix + 1, &["="]) {
            ix += 3;
        } else if is(ix, &["for"]) && is(ix + 1, &["connection"]) {
            return Err(QueryError::new(
                "Only a statement can be explained here, not what another session runs.",
            ));
        } else {
            break;
        }
    }
    Ok(all.get(ix).map_or("", |(start, _)| &sql[*start..]))
}

pub fn read(text: &str) -> Result<Plan, QueryError> {
    if text.contains(NO_TREE) {
        return Err(no_tree());
    }
    let broken = || QueryError::new("The server's plan can't be read.");
    if text.trim_start().starts_with("->") {
        return plan_tree::from_text(text).ok_or_else(broken);
    }
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| broken())?;
    let map = value.as_object().ok_or_else(broken)?;
    let plan = match map.contains_key("query_block") {
        true => plan_blocks::read(map),
        false => plan_tree::from_json(map),
    };
    let mut plan = plan.ok_or_else(broken)?;
    plan.raw = text.to_owned();
    Ok(plan)
}

fn no_tree() -> QueryError {
    QueryError::new(
        "MySQL can't measure an update or delete of a single table. Its plan can be shown without \
         running it.",
    )
}

/// Whether a statement that changes rows can be measured, and what that does.
pub async fn measuring(session: &Session, sql: &str) -> Result<Measuring, QueryError> {
    let sql = without_explain(sql)?;
    if !Version::of(session.server()).is_maria {
        // Ask before the user has to decide about something that can't work.
        let tree = session
            .fetch(&format!("explain format=tree\n{sql}"))
            .await?;
        if tree.iter().any(|row| row.text(0).contains(NO_TREE)) {
            return Err(no_tree());
        }
        return Ok(Measuring {
            about: "To measure this statement, MySQL looks for the rows as if it ran, but doesn't \
                    change them. Functions it calls do run. In a transaction that is rolled back, \
                    what they change doesn't stay either, except in tables without transactions."
                .to_owned(),
            can_roll_back: true,
            changes_rows: false,
        });
    }
    let kept = without_transactions(session, sql).await?;
    let is_open = session.transaction() == TransactionState::Open;
    Ok(match kept.as_slice() {
        [] => Measuring {
            about: "To measure this statement, the server has to run it. In a transaction that is \
                    rolled back, its changes don't stay. Values of AUTO_INCREMENT stay used, and \
                    so does everything that functions or triggers do to tables without \
                    transactions. Rows it changes are locked until it is done."
                .to_owned(),
            can_roll_back: true,
            changes_rows: true,
        },
        tables => {
            let mut about = String::from(
                "To measure this statement, the server has to run it, and that can't be undone: ",
            );
            for (ix, (table, engine)) in tables.iter().enumerate() {
                let comma = if ix > 0 { ", " } else { "" };
                let _ = write!(about, "{comma}{table} uses {engine}");
            }
            about.push_str(", which has no transactions.");
            if is_open {
                about.push_str(" What it changes there stays, even if you roll back later.");
            }
            Measuring {
                about,
                can_roll_back: false,
                changes_rows: true,
            }
        }
    })
}

/// The tables a statement names that keep every change, with their engine.
async fn without_transactions(
    session: &Session,
    sql: &str,
) -> Result<Vec<(ObjectName, String)>, QueryError> {
    let named = named_tables(sql);
    if named.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "select t.table_schema, t.table_name, t.engine
from information_schema.tables t join information_schema.engines e on e.engine = t.engine
where ifnull(e.transactions, 'NO') <> 'YES' and ({})
order by 1, 2",
        condition(&named)
    );
    let rows = session.fetch(&sql).await?;
    let tables = rows.iter().map(|row| {
        let name = ObjectName::new(row.text(0), row.text(1));
        (name, row.text(2).to_owned())
    });
    Ok(tables.collect())
}

/// A table as a statement names it. The schema is empty if it isn't given.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Named {
    alias: String,
    name: ObjectName,
}

fn named_tables(sql: &str) -> Vec<Named> {
    let analysis = analyze(sql, 0..sql.len(), &MySqlDialect);
    let mut named: Vec<Named> = Vec::new();
    for source in analysis.scopes.iter().flat_map(|scope| &scope.sources) {
        let SourceKind::Table(path) = &source.kind else {
            continue;
        };
        let name = match path.as_slice() {
            [name] => ObjectName::new("", name.text.clone()),
            [schema, name] => ObjectName::new(schema.text.clone(), name.text.clone()),
            _ => continue,
        };
        let one = Named {
            alias: source.name().unwrap_or_default().to_owned(),
            name,
        };
        if !named.contains(&one) {
            named.push(one);
        }
    }
    named
}

fn condition(named: &[Named]) -> String {
    let conditions = named.iter().map(|table| {
        let schema = match table.name.schema.as_str() {
            "" => "database()".to_owned(),
            schema => literal(schema),
        };
        format!(
            "t.table_schema = {schema} and t.table_name = {}",
            literal(&table.name.name)
        )
    });
    conditions.collect::<Vec<_>>().join(" or ")
}

/// Plans call tables by their alias, and most don't tell the name behind it.
pub async fn facts(session: &Session, sql: &str, plan: &Plan) -> Result<PlanFacts, QueryError> {
    let sql = without_explain(sql)?;
    let is_used = |node: &PlanNode, table: &Named| {
        node.alias.as_deref().or(node.target.as_deref()) == Some(table.alias.as_str())
    };
    let mut named = named_tables(sql);
    named.retain(|table| plan.nodes.iter().any(|node| is_used(node, table)));
    // The same alias for two tables could mean either.
    let all = named.clone();
    named.retain(|table| {
        let same = all.iter().filter(|other| other.alias == table.alias);
        same.count() == 1
    });
    let mut facts = PlanFacts::default();
    if named.is_empty() {
        return Ok(facts);
    }
    // For an index, a text needs a length, which nobody can guess.
    let sql = format!(
        "select t.table_schema, t.table_name, t.table_rows, database(),
    (select json_arrayagg(c.column_name) from information_schema.columns c
     where c.table_schema = t.table_schema and c.table_name = t.table_name
        and c.data_type not regexp 'text|blob|json|geom|point|linestring|polygon|vector')
from information_schema.tables t
where t.table_type = 'BASE TABLE' and ({})",
        condition(&named)
    );
    let rows = session.fetch(&sql).await?;
    let sql = format!(
        "select t.table_schema, t.table_name, t.index_name, t.column_name
from information_schema.statistics t where {}
order by t.table_schema, t.table_name, t.index_name, t.seq_in_index",
        condition(&named)
    );
    let parts = session.fetch(&sql).await?;
    let statistics = match Version::of(session.server()).is_maria {
        true => "select db_name, table_name from mysql.column_stats where hist_type is not null",
        false => "select schema_name, table_name from information_schema.column_statistics",
    };
    // Nobody is told to make statistics that may be there.
    let statistics = if_allowed(session, statistics).await?;
    let memory = session.fetch("select @@sort_buffer_size").await?;
    facts.work_memory = memory.iter().next().and_then(|row| row.parse(0));
    for table in named {
        let found = rows.iter().find(|row| {
            let schema = match table.name.schema.as_str() {
                "" => row.text(3),
                schema => schema,
            };
            row.text(0).eq_ignore_ascii_case(schema)
                && row.text(1).eq_ignore_ascii_case(&table.name.name)
        });
        let Some(row) = found else {
            continue;
        };
        let mut indexes: Vec<(&str, Vec<String>)> = Vec::new();
        let ours = |part: &crate::Row| (part.text(0), part.text(1)) == (row.text(0), row.text(1));
        for part in parts.iter().filter(ours) {
            // An expression has no column, and nothing after it helps here.
            let column = part.text(3).to_owned();
            match indexes.last_mut() {
                Some((name, columns)) if *name == part.text(2) => columns.push(column),
                _ => indexes.push((part.text(2), vec![column])),
            }
        }
        facts.tables.push(TableFacts {
            name: ObjectName::new(row.text(0), row.text(1)),
            alias: table.alias,
            rows: row.parse(2),
            columns: serde_json::from_str(row.text(4)).unwrap_or_default(),
            indexes: indexes.into_iter().map(|(_, columns)| columns).collect(),
            is_analyzed: statistics.as_ref().is_none_or(|all| {
                let mut all = all.iter();
                all.any(|one| (one.text(0), one.text(1)) == (row.text(0), row.text(1)))
            }),
            ..TableFacts::default()
        });
    }
    Ok(facts)
}

/// The tree in the form of the command line of MySQL, for both servers.
/// `operations` are its lines without the numbers.
pub fn as_text(plan: &Plan, operations: &[String]) -> String {
    let mut out = String::new();
    for (node, operation) in plan.nodes.iter().zip(operations) {
        let indent = "    ".repeat(node.depth);
        if let Some(name) = &node.subplan {
            let _ = writeln!(out, "{indent}-> {name}");
        }
        let _ = write!(out, "{indent}-> {operation}");
        if node.total_cost > 0. {
            let _ = write!(
                out,
                "  (cost={} rows={})",
                short(node.total_cost),
                short(node.estimated_rows)
            );
        }
        match node.actual {
            Some(actual) if actual.is_skipped() => out.push_str(" (never executed)"),
            Some(actual) => {
                let _ = write!(
                    out,
                    " (actual time={}..{} rows={} loops={})",
                    short(actual.startup),
                    short(actual.time / actual.loops),
                    short(actual.rows),
                    actual.loops
                );
            }
            None => {}
        }
        out.push('\n');
    }
    out
}

/// Three digits are enough.
fn short(number: f64) -> String {
    match number {
        100.0.. => format!("{number:.0}"),
        10.0.. => format!("{number:.1}"),
        _ => {
            let text = format!("{number:.3}");
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(version: &str) -> ServerInfo {
        ServerInfo {
            version: version.into(),
            ..ServerInfo::default()
        }
    }

    #[test]
    fn builds_the_statement() {
        let build = |version: &str, sql: &str, analyze| {
            let options = ExplainOptions {
                analyze,
                generic: false,
            };
            statement(&server(version), sql, options).map_err(|error| error.message)
        };
        for (version, sql, analyze, expected) in [
            ("8.4.1", "select 1", false, "explain format=json\nselect 1"),
            (
                "8.4.1",
                "select 1",
                true,
                "explain analyze format=json\nselect 1",
            ),
            ("8.0.30", "select 1", false, "explain format=tree\nselect 1"),
            ("8.0.30", "select 1", true, "explain analyze\nselect 1"),
            (
                "8.0.30",
                "delete from a",
                false,
                "explain format=json\ndelete from a",
            ),
            (
                "11.8.1-MariaDB",
                "(select 1)",
                false,
                "explain format=json\n(select 1)",
            ),
            (
                "11.8.1-MariaDB",
                "delete from a",
                true,
                "analyze format=json\ndelete from a",
            ),
            (
                "8.4.1",
                "/* x */ EXPLAIN ANALYZE FORMAT = tree select 1",
                false,
                "explain format=json\nselect 1",
            ),
            (
                "11.8.1-MariaDB",
                "analyze format=json with a as (select 1) select * from a",
                false,
                "explain format=json\nwith a as (select 1) select * from a",
            ),
        ] {
            assert_eq!(build(version, sql, analyze).as_deref(), Ok(expected));
        }
        for (version, sql, analyze, expected) in [
            ("8.4.1", "analyze table a", false, "ANALYZE has no plan"),
            (
                "8.4.1",
                "create table a (b int)",
                true,
                "CREATE has no plan",
            ),
            ("8.4.1", " -- nothing", false, "no statement"),
            (
                "8.4.1",
                "explain for connection 5",
                false,
                "another session",
            ),
            ("8.0.17", "select 1", true, "8.0.18"),
        ] {
            let error = build(version, sql, analyze).unwrap_err();
            assert!(error.contains(expected), "{sql}: {error}");
        }
    }

    #[test]
    fn the_form_is_set_where_there_are_two() {
        let set = |version: &str, sql: &str| settings(&server(version), sql).map(|it| it[0]);
        assert_eq!(set("8.0.30", "explain format=tree select 1"), None);
        assert_eq!(set("11.8.1-MariaDB", "explain format=json select 1"), None);
        let ends = |sql: &str, end: &str| set("8.4.1", sql).unwrap().ends_with(end);
        assert!(ends("explain format=json\nselect 1", "= 2"));
        assert!(ends(
            "explain format=json\nwith a as (select 1) delete from b",
            "= 1"
        ));
        assert!(ends(
            "explain analyze format=json\ndelete a from a, b",
            "= 2"
        ));
    }

    #[test]
    fn finds_the_tables_behind_names() {
        let sql = "with x as (select * from `Odd Name` o) \
                   update shop.items i join x on x.id = i.id set i.a = (select max(b) from c)";
        let found = named_tables(sql);
        let found: Vec<_> = found
            .iter()
            .map(|table| format!("{}={}.{}", table.alias, table.name.schema, table.name.name))
            .collect();
        for one in ["o=.Odd Name", "i=shop.items", "c=.c"] {
            assert!(found.iter().any(|other| other == one), "{one}: {found:?}");
        }
    }
}
