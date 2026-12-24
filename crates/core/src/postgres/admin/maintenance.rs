use std::collections::BTreeSet;

use super::{identifier, json_list, literal, qualified};
use crate::{
    QueryError, Session,
    admin::{
        IndexHealth, IndexReport, MaintenanceTarget, MaintenanceTask, Plan, PlanFacts, Progress,
        TableFacts, TableHealth,
    },
    catalog::ObjectName,
};

/// Measuring a table waits until nobody has it locked for good. This leaves
/// those out, so that a running full vacuum doesn't hold up the list.
const LOCKED: &str = "
locked as materialized (
    select l.relation from pg_locks l
    join pg_database d on d.oid = l.database and d.datname = current_database()
    where l.mode = 'AccessExclusiveLock' and l.relation is not null
)";

/// The space a table would need is worked out from the average width of its
/// columns: each row has a header and a pointer, and rows start at multiples
/// of eight bytes. Values that moved to the TOAST table don't count.
fn tables_query(major: u32) -> String {
    // From 17 on, maintaining is a privilege of its own.
    let maintain = match major {
        ..17 => "",
        _ => "or has_table_privilege(c.oid, 'maintain')",
    };
    format!(
        "with {LOCKED},
width as (
    select starelid, sum((1 - stanullfrac) * stawidth) as bytes, count(*) as columns,
        max(stanullfrac) > 0 as has_nulls
    from (
        select a.attrelid as starelid, s.null_frac as stanullfrac,
            least(s.avg_width, 2000) as stawidth
        from pg_stats s
        join pg_namespace n on n.nspname = s.schemaname
        join pg_class c on c.relnamespace = n.oid and c.relname = s.tablename
        join pg_attribute a on a.attrelid = c.oid and a.attname = s.attname
        where not s.inherited
    ) s group by starelid
)
select n.nspname, c.relname, c.relkind = 'm',
    case when l.relation is null then pg_table_size(c.oid) end,
    case when l.relation is null then pg_indexes_size(c.oid) end,
    case when c.reltuples < 0 then t.n_live_tup
        else greatest(t.n_live_tup, 0) end, t.n_dead_tup,
    case when l.relation is null and c.reltuples > 0 and c.relpages > 0
            and w.columns = (select count(*) from pg_attribute a
                where a.attrelid = c.oid and a.attnum > 0 and not a.attisdropped) then
        greatest(0, pg_relation_size(c.oid) - ceil(
            c.reltuples * (
                4 + 8 * ceil((24 + case when w.has_nulls then (w.columns + 7) / 8 else 0 end
                    + w.bytes + 2) / 8)
            ) / ((b.size - 24) * coalesce((
                select split_part(o, '=', 2)::float from unnest(c.reloptions) o
                where o like 'fillfactor=%'), 100) / 100)
        ) * b.size) end,
    t.n_mod_since_analyze,
    extract(epoch from now() - greatest(t.last_vacuum, t.last_autovacuum)),
    extract(epoch from now() - greatest(t.last_analyze, t.last_autoanalyze)),
    (select ic.relname from pg_index i join pg_class ic on ic.oid = i.indexrelid
     where i.indrelid = c.oid and i.indisclustered),
    exists (select from pg_index i where i.indrelid = c.oid and i.indisunique and i.indisvalid
        and i.indpred is null and i.indexprs is null),
    pg_has_role(c.relowner, 'usage')
        or (select pg_has_role(datdba, 'usage') from pg_database
            where datname = current_database()) {maintain}
from pg_class c
join pg_namespace n on n.oid = c.relnamespace
join pg_stat_all_tables t on t.relid = c.oid
left join width w on w.starelid = c.oid
left join locked l on l.relation = c.oid
cross join (select current_setting('block_size')::float as size) b
where c.relkind in ('r', 'm') and c.relpersistence <> 't'
    and n.nspname not in ('pg_catalog', 'information_schema') and n.nspname !~ '^pg_(toast|temp)'
order by 1, 2"
    )
}

pub async fn tables(session: &Session) -> Result<Vec<TableHealth>, QueryError> {
    let rows = session.fetch(&tables_query(session.server().major)).await?;
    let tables = rows.iter().map(|row| TableHealth {
        name: ObjectName::new(row.text(0), row.text(1)),
        is_materialized_view: row.bool(2),
        bytes: row.parse(3),
        index_bytes: row.parse(4),
        live_rows: row.parse(5).unwrap_or_default(),
        dead_rows: row.parse(6).unwrap_or_default(),
        bloat_bytes: row.parse(7),
        changed_rows: row.parse(8).unwrap_or_default(),
        vacuumed: row.parse(9),
        analyzed: row.parse(10),
        clustered_on: row.string(11),
        has_unique_index: row.bool(12),
        can_maintain: row.bool(13),
        ..TableHealth::default()
    });
    Ok(tables.collect())
}

fn indexes_query(major: u32) -> String {
    let used = match major {
        ..16 => "null",
        _ => "extract(epoch from now() - s.last_idx_scan)",
    };
    let maintain = match major {
        ..17 => "",
        _ => "or has_table_privilege(t.oid, 'maintain')",
    };
    format!(
        "with {LOCKED},
known as (
    select i.*, c.relname, c.relam, c.relnamespace, exists (
            select from pg_constraint k where k.conindid = i.indexrelid
        ) or i.indisreplident or i.indisclustered as is_needed
    from pg_index i join pg_class c on c.oid = i.indexrelid
    where c.relkind = 'i'
)
select n.nspname, i.relname, t.relname,
    regexp_replace(pg_get_indexdef(i.indexrelid), '^.* USING ', ''),
    case when l.relation is null then pg_relation_size(i.indexrelid) end,
    s.idx_scan, {used}, i.indisunique or i.is_needed, not i.indisvalid,
    (select o.relname from known o
     where o.indrelid = i.indrelid and o.indexrelid <> i.indexrelid and o.indisvalid
        and i.indisvalid
        and o.relam = i.relam and o.indkey = i.indkey and o.indclass = i.indclass
        and o.indcollation = i.indcollation and o.indoption = i.indoption
        and o.indnkeyatts = i.indnkeyatts and (o.indisunique or not i.indisunique)
        and pg_get_expr(o.indexprs, o.indrelid) is not distinct from
            pg_get_expr(i.indexprs, i.indrelid)
        and pg_get_expr(o.indpred, o.indrelid) is not distinct from
            pg_get_expr(i.indpred, i.indrelid)
        and not i.is_needed
        -- Of two equal ones only one can go.
        and (o.indisunique > i.indisunique or o.is_needed or o.indexrelid < i.indexrelid)
     order by o.indexrelid limit 1),
    pg_has_role(t.relowner, 'usage')
        or (select pg_has_role(datdba, 'usage') from pg_database
            where datname = current_database()) {maintain}
from known i
join pg_class t on t.oid = i.indrelid
join pg_namespace n on n.oid = i.relnamespace
left join pg_stat_all_indexes s on s.indexrelid = i.indexrelid
left join locked l on l.relation in (i.indexrelid, i.indrelid)
where t.relpersistence <> 't'
    and n.nspname not in ('pg_catalog', 'information_schema') and n.nspname !~ '^pg_(toast|temp)'
order by 1, 3, 2"
    )
}

const INDEXES_SINCE: &str = "
select (select stats_reset::timestamptz(0) from pg_stat_database
    where datname = current_database()), pg_is_in_recovery()";

pub async fn indexes(session: &Session) -> Result<IndexReport, QueryError> {
    let rows = session
        .fetch(&indexes_query(session.server().major))
        .await?;
    let indexes = rows.iter().map(|row| IndexHealth {
        name: ObjectName::new(row.text(0), row.text(1)),
        table: row.text(2).to_owned(),
        definition: row.text(3).to_owned(),
        bytes: row.parse(4),
        scans: Some(row.parse(5).unwrap_or_default()),
        used: row.parse(6),
        is_needed: row.bool(7),
        is_invalid: row.bool(8),
        same_as: row.string(9),
        can_maintain: row.bool(10),
    });
    let indexes = indexes.collect();
    let since = session.fetch(INDEXES_SINCE).await?;
    let since = since.iter().next();
    Ok(IndexReport {
        indexes,
        since: since.and_then(|row| row.string(0)),
        is_standby: since.is_some_and(|row| row.bool(1)),
    })
}

pub fn statement(task: &MaintenanceTask, target: Option<&MaintenanceTarget>) -> Option<String> {
    if matches!(target, Some(MaintenanceTarget::Tables(_))) {
        return None;
    }
    let name = target.and_then(MaintenanceTarget::name);
    let name = name.map(|name| qualified(&name.schema, &name.name));
    let is_index = matches!(target, Some(MaintenanceTarget::Index(_)));
    let on = |name: &Option<String>| match name {
        Some(name) => format!(" {name}"),
        None => String::new(),
    };
    Some(match task {
        MaintenanceTask::Vacuum {
            full,
            analyze,
            freeze,
        } => {
            let options = [(full, "full"), (freeze, "freeze"), (analyze, "analyze")];
            let options: Vec<_> = options
                .iter()
                .filter(|(wanted, _)| **wanted)
                .map(|(_, option)| *option)
                .collect();
            let options = match options.is_empty() {
                true => String::new(),
                false => format!(" ({})", options.join(", ")),
            };
            (!is_index).then(|| format!("vacuum{options}{}", on(&name)))?
        }
        MaintenanceTask::Analyze => (!is_index).then(|| format!("analyze{}", on(&name)))?,
        MaintenanceTask::Reindex { concurrently } => {
            let kind = if is_index { "index" } else { "table" };
            let concurrently = if *concurrently { " concurrently" } else { "" };
            format!("reindex {kind}{concurrently} {}", name?)
        }
        MaintenanceTask::Cluster { index } => {
            let using = match index {
                Some(index) => format!(" using {}", identifier(index)),
                None => String::new(),
            };
            (!is_index).then_some(())?;
            format!("cluster {}{using}", name?)
        }
        MaintenanceTask::Refresh { concurrently } => {
            let concurrently = if *concurrently { "concurrently " } else { "" };
            format!("refresh materialized view {concurrently}{}", name?)
        }
        MaintenanceTask::Optimize | MaintenanceTask::Check { .. } | MaintenanceTask::Repair => {
            return None;
        }
    })
}

/// Only one of them has a row for a session at a time.
pub async fn progress(session: &Session, of: i64) -> Result<Option<Progress>, QueryError> {
    let sql = format!(
        "select phase, case phase when 'vacuuming heap' then heap_blks_vacuumed
        else heap_blks_scanned end, heap_blks_total
from pg_stat_progress_vacuum where pid = {of}
union all
select phase, case phase when 'computing extended statistics' then ext_stats_computed
        else sample_blks_scanned end,
    case phase when 'computing extended statistics' then ext_stats_total
        else sample_blks_total end
from pg_stat_progress_analyze where pid = {of}
union all
select phase, heap_blks_scanned, heap_blks_total
from pg_stat_progress_cluster where pid = {of}
union all
select phase, case when blocks_total > 0 then blocks_done else tuples_done end,
    case when blocks_total > 0 then blocks_total else tuples_total end
from pg_stat_progress_create_index where pid = {of}"
    );
    let rows = session.fetch(&sql).await?;
    // A vacuum with analyze is in the first and then in the second. While
    // building an index, `CLUSTER` is in two at once, and the last says more.
    Ok(rows.iter().last().map(|row| {
        let (done, all) = (row.parse::<f32>(1), row.parse::<f32>(2));
        let is_counted = !["initializing", "performing final cleanup"].contains(&row.text(0));
        Progress {
            phase: row.text(0).to_owned(),
            done: match (done, all) {
                (Some(done), Some(all)) if all > 0. && is_counted => {
                    Some((done / all).clamp(0., 1.))
                }
                _ => None,
            },
        }
    }))
}

pub async fn plan_facts(session: &Session, plan: &Plan) -> Result<PlanFacts, QueryError> {
    let names: BTreeSet<_> = plan
        .nodes
        .iter()
        .filter_map(|node| node.relation.as_ref())
        .map(|name| format!("({}, {})", literal(&name.schema), literal(&name.name)))
        .collect();
    let mut facts = PlanFacts::default();
    if names.is_empty() && plan.nodes.iter().all(|node| node.spilled_bytes.is_none()) {
        return Ok(facts);
    }
    let memory = "select setting::float * 1024 from pg_settings where name = 'work_mem'";
    let rows = session.fetch(memory).await?;
    facts.work_memory = rows.iter().next().and_then(|row| row.parse(0));
    if names.is_empty() {
        return Ok(facts);
    }
    let names = names.into_iter().collect::<Vec<_>>().join(", ");
    let sql = format!(
        "select n.nspname, c.relname, case when c.reltuples >= 0 then c.reltuples end,
    (select json_agg(a.attname order by a.attnum) from pg_attribute a
     where a.attrelid = c.oid and a.attnum > 0 and not a.attisdropped),
    (select json_agg((
        select json_agg(coalesce(a.attname, pg_get_indexdef(i.indexrelid, k.place::int, true))
            order by k.place)
        from unnest(i.indkey) with ordinality k (number, place)
        left join pg_attribute a on a.attrelid = i.indrelid and a.attnum = k.number
            and k.number > 0
        where k.place <= i.indnkeyatts))
     from pg_index i where i.indrelid = c.oid and i.indisvalid and i.indpred is null),
    coalesce(s.last_analyze, s.last_autoanalyze) is not null
        or exists (select from pg_stats p
            where p.schemaname = n.nspname and p.tablename = c.relname),
    s.n_mod_since_analyze, pn.nspname, p.relname
from (values {names}) wanted (schema, name)
join pg_namespace n on n.nspname = wanted.schema
join pg_class c on c.relnamespace = n.oid and c.relname = wanted.name
left join pg_stat_all_tables s on s.relid = c.oid
left join pg_class p on c.relispartition
    and p.oid = (select root from pg_partition_root(c.oid) as root)
left join pg_namespace pn on pn.oid = p.relnamespace"
    );
    let rows = session.fetch(&sql).await?;
    let tables = rows.iter().map(|row| TableFacts {
        name: ObjectName::new(row.text(0), row.text(1)),
        alias: String::new(),
        rows: row.parse(2),
        columns: json_list(row.get(3)),
        indexes: row
            .get(4)
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default(),
        is_analyzed: row.bool(5),
        changed_rows: row.parse(6).unwrap_or_default(),
        parent: row.string(8).map(|name| ObjectName::new(row.text(7), name)),
    });
    facts.tables = tables.collect();
    Ok(facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_statements() {
        use MaintenanceTask::*;
        let table = MaintenanceTarget::Table(ObjectName::new("a b", "c"));
        let index = MaintenanceTarget::Index(ObjectName::new("a", "i"));
        let vacuum = |full, analyze, freeze| Vacuum {
            full,
            analyze,
            freeze,
        };
        for (task, target, sql) in [
            (vacuum(false, false, false), None, Some("vacuum")),
            (
                vacuum(true, true, true),
                Some(&table),
                Some("vacuum (full, freeze, analyze) \"a b\".\"c\""),
            ),
            (Analyze, Some(&table), Some("analyze \"a b\".\"c\"")),
            (Analyze, Some(&index), None),
            (
                Reindex { concurrently: true },
                Some(&index),
                Some("reindex index concurrently \"a\".\"i\""),
            ),
            (
                Reindex {
                    concurrently: false,
                },
                None,
                None,
            ),
            (
                Cluster {
                    index: Some("i".into()),
                },
                Some(&table),
                Some("cluster \"a b\".\"c\" using \"i\""),
            ),
            (
                Refresh { concurrently: true },
                Some(&table),
                Some("refresh materialized view concurrently \"a b\".\"c\""),
            ),
        ] {
            assert_eq!(statement(&task, target).as_deref(), sql, "{task:?}");
        }
    }
}
