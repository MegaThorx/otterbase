use super::if_allowed;
use crate::{
    QueryError, Session,
    admin::{StatementOrder, StatementStats, Statements, StatementsQuery, TurnOn, TurnOnStep},
};

pub const DIGESTS: &str = "performance_schema.events_statements_summary_by_digest";

const PROBE: &str = "
select @@performance_schema,
    (select count(*) from performance_schema.setup_consumers
     where name in ('global_instrumentation', 'thread_instrumentation', 'statements_digest')
         and enabled = 'YES'),
    (select count(*) from information_schema.columns
     where table_schema = 'performance_schema'
         and table_name = 'events_statements_summary_by_digest'
         and column_name = 'QUERY_SAMPLE_TEXT')";

const TURN_ON: &str = "UPDATE performance_schema.setup_consumers SET enabled = 'YES'
WHERE name IN ('global_instrumentation', 'thread_instrumentation', 'statements_digest')";

/// The server counts in picoseconds.
const PER_MILLISECOND: f64 = 1e9;

pub async fn read(session: &Session, query: &StatementsQuery) -> Result<Statements, QueryError> {
    let may_not = || {
        QueryError::new(
            "You may not read the statistics. Ask an administrator for: GRANT SELECT ON \
             performance_schema.* TO your user.",
        )
    };
    let probe = if_allowed(session, PROBE).await?.ok_or_else(may_not)?;
    let row = probe.iter().next();
    let row = row.ok_or_else(|| QueryError::new("The server didn't answer."))?;
    if !row.bool(0) {
        return Ok(Statements::Off(turn_on()));
    }
    if row.parse::<u32>(1) != Some(3) {
        return Ok(Statements::Off(TurnOn {
            why: "The server is told not to keep statistics about its statements.".into(),
            steps: vec![TurnOnStep {
                text: "Tell it to do so. This holds until the server starts again.".into(),
                code: Some(TURN_ON.into()),
                is_sql: true,
            }],
        }));
    }
    let list = list_query(query, row.bool(2));
    let list = if_allowed(session, &list).await?.ok_or_else(may_not)?;
    let statements = list.iter().map(|row| {
        let number = |column| row.parse::<f64>(column).unwrap_or_default();
        let time = |column| number(column) / PER_MILLISECOND;
        StatementStats {
            id: row.text(0).to_owned(),
            sql: row.string(1),
            database: row.text(2).to_owned(),
            calls: number(3),
            total_time: time(4),
            mean_time: time(5),
            min_time: time(6),
            max_time: time(7),
            rows: number(8),
            rows_read: number(9),
            without_index: number(10),
            disk_tables: number(11),
            // A long one is cut off, and can't run.
            example: row.string(12).filter(|sql| !sql.ends_with("...")),
            ..StatementStats::default()
        }
    });
    let statements = statements.collect();
    let totals = session.fetch(&totals_query(query)).await?;
    let totals = totals.iter().next();
    let uncounted = totals.and_then(|row| row.parse::<f64>(2)).unwrap_or(0.);
    Ok(Statements::Ready {
        statements,
        schema: String::new(),
        total_time: totals.and_then(|row| row.parse::<f64>(0)).unwrap_or(0.) / PER_MILLISECOND,
        since: totals.and_then(|row| row.string(1)),
        can_reset: true,
        hidden: (uncounted > 0.).then(|| {
            "The server has no room for more statements, so new ones are missing here. Reset the \
             list, or raise performance_schema_digests_size in its configuration."
                .to_owned()
        }),
    })
}

fn filter(query: &StatementsQuery) -> &'static str {
    match query.this_database {
        true => "(database() is null or schema_name = database())",
        false => "true",
    }
}

fn list_query(query: &StatementsQuery, has_examples: bool) -> String {
    let order = match query.order {
        StatementOrder::MeanTime => "avg_timer_wait",
        StatementOrder::MaxTime => "max_timer_wait",
        StatementOrder::Calls => "count_star",
        StatementOrder::Rows => "sum_rows_sent + sum_rows_affected",
        StatementOrder::RowsRead => "sum_rows_examined",
        StatementOrder::WithoutIndex => "sum_no_index_used",
        StatementOrder::DiskTables => "sum_created_tmp_disk_tables",
        // It doesn't count blocks.
        StatementOrder::TotalTime | StatementOrder::BlocksRead | StatementOrder::TempBlocks => {
            "sum_timer_wait"
        }
    };
    let example = if has_examples {
        "query_sample_text"
    } else {
        "null"
    };
    format!(
        "select digest, digest_text, schema_name, count_star, sum_timer_wait, avg_timer_wait,
    min_timer_wait, max_timer_wait, sum_rows_sent + sum_rows_affected, sum_rows_examined,
    sum_no_index_used, sum_created_tmp_disk_tables, {example}
from {DIGESTS}
where digest is not null and {}
order by {order} desc, digest
limit {}",
        filter(query),
        query.limit
    )
}

/// Statements that there was no room for share one row without a digest.
fn totals_query(query: &StatementsQuery) -> String {
    let filter = filter(query);
    format!(
        "select sum(if({filter}, sum_timer_wait, 0)),
    date_format(min(if({filter}, first_seen, null)), '%Y-%m-%d %H:%i:%s'),
    sum(if(digest is null, count_star, 0))
from {DIGESTS}"
    )
}

fn turn_on() -> TurnOn {
    let step = |text: &str, code: Option<&str>, is_sql| TurnOnStep {
        text: text.into(),
        code: code.map(Into::into),
        is_sql,
    };
    TurnOn {
        why: "The server can keep statistics about its statements, in its performance schema. \
              That is off here, and can only be turned on when the server starts."
            .into(),
        steps: vec![
            step(
                "Write this into the configuration of the server, which is often \
                 /etc/mysql/my.cnf or a file in a folder next to it. On a hosted server it is a \
                 parameter in the settings of the provider.",
                Some("[mysqld]\nperformance_schema = ON"),
                false,
            ),
            step(
                "Restart the server. Everyone who is connected is disconnected by that.",
                None,
                false,
            ),
            step(
                "Check that it is on.",
                Some("select @@performance_schema"),
                true,
            ),
        ],
    }
}
