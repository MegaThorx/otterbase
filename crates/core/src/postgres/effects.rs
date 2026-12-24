//! Finds out what a query does besides reading.

use std::collections::BTreeSet;

use super::dialect::{PostgresDialect, RULES};
use crate::{
    Dialect as _, Session,
    dialect::{TokenKind, tokens},
};

/// Whether nothing the server runs for a statement can write.
///
/// [`Dialect::only_reads`](crate::Dialect::only_reads) has seen to the
/// functions that the statement calls by name. This looks at everything else
/// that can lead to one. `STABLE` and `IMMUTABLE` are no more than a promise,
/// as such a function can still call another one that writes, so only those
/// that come with Postgres or are written in C are trusted.
pub(super) async fn only_reads(session: &Session, statement: &str) -> bool {
    let Some(names) = names(statement) else {
        return false;
    };
    let answer = session.fetch(&query(&names, statement)).await;
    answer.is_ok_and(|rows| {
        rows.iter()
            .next()
            .is_some_and(|row| row.get(0) == Some("safe"))
    })
}

/// Every name in a statement as the catalog has it, whatever it stands for.
/// `None` if one is written with escapes.
fn names(statement: &str) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for token in tokens(statement, &RULES) {
        let text = &statement[token.range];
        match token.kind {
            TokenKind::Word => {
                names.insert(text.to_ascii_lowercase());
                // Some encodings have more letters to fold.
                if !text.is_ascii() {
                    names.insert(text.to_lowercase());
                }
            }
            TokenKind::QuotedIdentifier => {
                let name = text.strip_prefix('"')?.strip_suffix('"')?;
                names.insert(name.replace("\"\"", "\""));
            }
            _ => {}
        }
    }
    Some(names)
}

/// Objects that were there from the beginning have smaller numbers.
const FIRST_OWN: u32 = 16384;

/// Built-in functions that are only volatile because they don't return the same
/// twice.
const HARMLESS: &str = "^(random|random_normal|clock_timestamp|timeofday|gen_random_uuid|uuidv4|\
    uuidv7|array_sample|array_shuffle|current_query|currval|lastval|pg_[a-z_]*_size|\
    pg_is_in_recovery|pg_sleep|pg_sleep_for|pg_sleep_until|pg_stat_get_[a-z_]*|pg_lock_status|\
    pg_blocking_pids|pg_sequence_last_value)$";

fn query(names: &BTreeSet<String>, statement: &str) -> String {
    let quote = |text: &str| PostgresDialect.quote_literal(text);
    // As a `name`, a long one is cut off like the server does it.
    let names: Vec<_> = names.iter().map(|name| quote(name)).collect();
    let names = format!("array[{}]::name[]", names.join(","));
    let statement = quote(statement);
    format!(
        "\
with recursive
-- Functions that may write. Built-in ones that run a query from a text or read
-- a table by its name are among them.
unsafe as materialized (
  select p.oid from pg_proc p join pg_language l on l.oid = p.prolang
  where case when p.oid < {FIRST_OWN}
    then (p.provolatile = 'v' and p.proname !~ '{HARMLESS}') or p.proname ~ '_to_xml'
    else p.provolatile <> 'i' or l.lanname not in ('c', 'internal')
      or exists (select from pg_aggregate a where a.aggfnoid = p.oid) end),
-- Everything that is read, through views, partitions, and row policies.
reads (oid) as (
  select oid from pg_class where relname = any({names}) and relkind in ('r', 'p', 'v', 'f')
  union
  select next.oid from reads, lateral (
    select d.refobjid from pg_rewrite r
      join pg_depend d on d.classid = 'pg_rewrite'::regclass and d.objid = r.oid
      where r.ev_class = reads.oid and r.ev_type = '1' and d.refclassid = 'pg_class'::regclass
    union all
    select d.refobjid from pg_policy p
      join pg_depend d on d.classid = 'pg_policy'::regclass and d.objid = p.oid
      where p.polrelid = reads.oid and d.refclassid = 'pg_class'::regclass
    union all
    select inhrelid from pg_inherits where inhparent = reads.oid) next (oid)),
-- Expressions that can be evaluated on the way. The checks of domains are, with
-- a cast that need not be visible.
runs (class, oid, tree) as (
  select 'pg_rewrite'::regclass, r.oid, r.ev_action::text
    from reads join pg_class c using (oid) join pg_rewrite r on r.ev_class = c.oid
    where c.relkind = 'v' and r.ev_type = '1' and c.oid >= {FIRST_OWN}
  union all
  select 'pg_policy'::regclass, p.oid, p.polqual::text
    from reads join pg_policy p on p.polrelid = reads.oid
  union all
  select 'pg_constraint'::regclass, oid, conbin::text
    from pg_constraint where contypid <> 0 and oid >= {FIRST_OWN})
select case when
  -- Whatever is on the other server.
  exists (select from reads join pg_class using (oid) where relkind = 'f')
  or exists (select from runs join pg_depend d on d.classid = runs.class and d.objid = runs.oid
    where (d.refclassid = 'pg_proc'::regclass and d.refobjid in (table unsafe))
      or (d.refclassid = 'pg_operator'::regclass and d.refobjid in
        (select oid from pg_operator where oprcode in (table unsafe))))
  -- Nothing depends on built-in functions in a way that is written down.
  or exists (select from runs, regexp_matches(runs.tree,
      ':(?:funcid|aggfnoid|winfnoid|opfuncid) (\\d+)', 'g') found (ids)
    where ids[1]::oid in (table unsafe))
  -- The same names and signs as built-in ones can stand for others, and
  -- `row.name` can call a function.
  or exists (select from pg_proc where proname = any({names}) and oid >= {FIRST_OWN}
    and oid in (table unsafe))
  or exists (select from pg_operator where oid >= {FIRST_OWN} and oprcode in (table unsafe)
    and strpos({statement}, oprname) > 0)
  -- What runs without any sign of it: casts, and comparing to sort or group.
  or exists (select from pg_cast where oid >= {FIRST_OWN} and castfunc in (table unsafe))
  or exists (select from pg_amproc where oid >= {FIRST_OWN} and amproc in (table unsafe))
  or exists (select from pg_range where rngtypid >= {FIRST_OWN}
    and (rngcanonical in (table unsafe) or rngsubdiff in (table unsafe)))
then 'unsafe' else 'safe' end"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_those_of_the_catalog() {
        let found = names("select A.\"B\"\"b\", 'x' from Ä -- c").unwrap();
        let found: Vec<_> = found.iter().map(String::as_str).collect();
        assert_eq!(found, ["B\"b", "a", "from", "select", "Ä", "ä"]);
        assert_eq!(names("select * from U&\"\\0061\""), None);
    }
}
