//! How much space tables take up. The server has to look at every file, so
//! this is no part of the catalog.

use super::introspect::read;
use std::collections::HashMap;

use super::introspect::relation_kind;
use crate::{Dialect as _, QueryError, Session, catalog::*, postgres::PostgresDialect};

pub(super) async fn sizes(
    session: &Session,
    schema: &str,
    table: Option<&str>,
) -> Result<Vec<RelationSize>, QueryError> {
    let mut only = format!("n.nspname = {}", PostgresDialect.quote_literal(schema));
    if let Some(table) = table {
        only += &format!(" and c.relname = {}", PostgresDialect.quote_literal(table));
    }
    // Asking for a size waits for whoever has the table locked. Not for long.
    session
        .fetch("select set_config('lock_timeout', '3s', false)")
        .await?;
    let tables = format!(
        "\
select c.relname, c.relkind, c.rows, c.main, c.toast, c.indexes
from (
  select c.relname, c.relkind, x.*
  from pg_catalog.pg_class c
  join pg_catalog.pg_namespace n on n.oid = c.relnamespace
  cross join lateral (
    select sum(nullif(l.reltuples, -1)::numeric)::bigint as rows,
           sum(pg_table_size(l.oid) - t.size)::bigint as main, sum(t.size)::bigint as toast,
           sum(pg_indexes_size(l.oid))::bigint as indexes
    from (select c.oid as leaf where c.relkind <> 'p'
          union all
          select p.relid from pg_partition_tree(case c.relkind when 'p' then c.oid end) p
          where p.isleaf) leaves
    join pg_catalog.pg_class l on l.oid = leaves.leaf and l.relkind in ('r', 'm')
    cross join lateral (
      select coalesce(pg_total_relation_size(nullif(l.reltoastrelid, 0)), 0) as size) t
  ) x
  where {only} and c.relkind in ('r', 'm', 'p')
) c
order by c.relname collate \"C\""
    );
    let indexes = format!(
        "\
select c.relname, x.relname, sum(pg_relation_size(l.leaf))::bigint
from pg_catalog.pg_index i
join pg_catalog.pg_class c on c.oid = i.indrelid
join pg_catalog.pg_class x on x.oid = i.indexrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
cross join lateral (
  select x.oid as leaf where x.relkind <> 'I'
  union all
  select p.relid from pg_partition_tree(case x.relkind when 'I' then x.oid end) p
  where p.isleaf) l
where {only} and c.relkind in ('r', 'm', 'p')
group by 1, 2
order by x.relname collate \"C\""
    );
    let mut by_table = HashMap::<String, Vec<IndexSize>>::new();
    for row in read(session, &indexes).await?.iter() {
        by_table
            .entry(row.text(0).to_owned())
            .or_default()
            .push(IndexSize {
                name: row.text(1).to_owned(),
                bytes: row.parse(2).unwrap_or_default(),
            });
    }
    let rows = read(session, &tables).await?;
    let sizes = rows.iter().map(|row| RelationSize {
        name: row.text(0).to_owned(),
        kind: relation_kind(row.text(1)),
        estimated_rows: row.parse(2),
        // Tables can go away while the server is looking.
        table: row.parse(3).unwrap_or_default(),
        toast: Some(row.parse(4).unwrap_or_default()),
        indexes: row.parse(5).unwrap_or_default(),
        index_sizes: by_table.remove(row.text(0)).unwrap_or_default(),
    });
    Ok(sizes.collect())
}
