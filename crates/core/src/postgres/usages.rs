//! Finds out where an object is used: from what the server keeps track of, and
//! from the text of routines, which it doesn't look into.

use super::introspect::{relation_kind, routine_kind, type_kind};
use crate::{
    Dialect as _, QueryError, Row, Session, catalog::*, dialect::mentions,
    postgres::PostgresDialect,
};

pub(super) async fn usages(
    session: &Session,
    object: &ObjectRef,
) -> Result<Vec<Usage>, QueryError> {
    if !object.kind.has_usages() {
        return Ok(Vec::new());
    }
    session
        .fetch("select set_config('search_path', '', false), set_config('jit', 'off', false)")
        .await?;
    let rows = session
        .fetch(&dependencies(object, session.server().major))
        .await?;
    let mut usages: Vec<_> = rows.iter().filter_map(dependent).collect();
    if let Some(sql) = bodies(object) {
        let rows = session.fetch(&sql).await?;
        for row in rows.iter() {
            in_body(object, row, &mut usages);
        }
    }
    Ok(usages)
}

/// The rows of `pg_depend` that lead to the object.
fn target(object: &ObjectRef, major: u32) -> String {
    let schema = PostgresDialect.quote_literal(&object.name.schema);
    let name = PostgresDialect.quote_literal(&object.name.name);
    let detail = PostgresDialect.quote_literal(object.detail.as_deref().unwrap_or_default());
    let relation = format!(
        "pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace
         where n.nspname = {schema} and c.relname = {name}"
    );
    let multirange = match major {
        ..14 => "",
        _ => {
            "union all select mr.rngmultitypid from pg_catalog.pg_range mr where mr.rngtypid = t.oid"
        }
    };
    // A column of `mood[]` uses `mood` as well.
    let types = format!(
        "select 'pg_catalog.pg_type'::regclass, x.oid, 0, 0 from pg_catalog.pg_type t
         cross join lateral (select t.oid union all select t.typarray {multirange}) x (oid)"
    );
    match object.kind {
        ObjectKind::Column => format!(
            "select 'pg_catalog.pg_class'::regclass, c.oid, a.attnum::int4, 0 from pg_catalog.pg_attribute a
             join (select c.oid from {relation}) c on c.oid = a.attrelid
             where a.attname = {detail} and not a.attisdropped"
        ),
        // With what uses its rows as a type.
        ObjectKind::Relation(_) => format!(
            "select 'pg_catalog.pg_class'::regclass, c.oid, 0, c.oid from {relation}
             union all {types} where t.typrelid in (select c.oid from {relation})"
        ),
        ObjectKind::Sequence => {
            format!("select 'pg_catalog.pg_class'::regclass, c.oid, 0, c.oid from {relation}")
        }
        ObjectKind::Routine(_) => format!(
            "select 'pg_catalog.pg_proc'::regclass, p.oid, 0, 0 from pg_catalog.pg_proc p
             join pg_catalog.pg_namespace n on n.oid = p.pronamespace
             where n.nspname = {schema} and p.proname = {name}
               and oidvectortypes(p.proargtypes) = {detail}"
        ),
        ObjectKind::Type(_) => format!(
            "{types} join pg_catalog.pg_namespace n on n.oid = t.typnamespace
             where n.nspname = {schema} and t.typname = {name}"
        ),
        ObjectKind::Extension => format!(
            "select 'pg_catalog.pg_extension'::regclass, e.oid, 0, 0
             from pg_catalog.pg_extension e where e.extname = {name}"
        ),
        _ => format!(
            "select 'pg_catalog.pg_foreign_server'::regclass, s.oid, 0, 0
             from pg_catalog.pg_foreign_server s where s.srvname = {name}"
        ),
    }
}

/// Rows of what it is, the exact kind, schema, name, and the part. `own` is
/// the object if that is a table: its own parts are no news.
fn dependencies(object: &ObjectRef, major: u32) -> String {
    let target = target(object, major);
    let kinds = match object.kind {
        ObjectKind::Extension => "'e'",
        _ => "'n', 'a'",
    };
    format!(
        "\
with target (classid, objid, part, own) as ({target}),
found as (
  select distinct d.classid, d.objid, d.objsubid, (select max(own) from target) as own
  from target t
  join pg_catalog.pg_depend d on d.refclassid = t.classid and d.refobjid = t.objid
   and (t.part = 0 or d.refobjsubid = t.part)
  where d.deptype in ({kinds}) and t.objid <> 0
)
select case when w.rulename = '_RETURN' then 'relation' else 'rule' end, c.relkind,
       n.nspname, c.relname, nullif(w.rulename, '_RETURN')
from found d
join pg_catalog.pg_rewrite w on d.classid = 'pg_catalog.pg_rewrite'::regclass and w.oid = d.objid
join pg_catalog.pg_class c on c.oid = w.ev_class
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where c.oid <> d.own
  and not exists (select from target t where t.objid = c.oid and w.rulename = '_RETURN')
union
select case o.contype when 'f' then 'foreign key' else 'constraint' end, c.relkind,
       n.nspname, c.relname, o.conname
from found d
join pg_catalog.pg_constraint o
  on d.classid = 'pg_catalog.pg_constraint'::regclass and o.oid = d.objid
join pg_catalog.pg_class c on c.oid = o.conrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where o.contype not in ('t', 'n') and (c.oid <> d.own or o.confrelid = d.own)
  and not (o.contype = 'f' and o.conparentid <> 0)
union
select 'type', t.typtype, n.nspname, t.typname, null
from found d
join pg_catalog.pg_constraint o
  on d.classid = 'pg_catalog.pg_constraint'::regclass and o.oid = d.objid
join pg_catalog.pg_type t on t.oid = o.contypid
join pg_catalog.pg_namespace n on n.oid = t.typnamespace
union
select case when c.relkind = 'S' then 'sequence' when c.relkind = 'c' then 'type'
            when d.objsubid > 0 then 'column' else 'relation' end,
       c.relkind, n.nspname, c.relname, a.attname
from found d
join pg_catalog.pg_class c on d.classid = 'pg_catalog.pg_class'::regclass and c.oid = d.objid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
left join pg_catalog.pg_attribute a
  on a.attrelid = c.oid and a.attnum = d.objsubid and d.objsubid > 0 and c.relkind <> 'c'
where c.relkind in ('r', 'p', 'v', 'm', 'f', 'S', 'c')
union
select 'index', c.relkind, n.nspname, c.relname, ic.relname
from found d
join pg_catalog.pg_index i on d.classid = 'pg_catalog.pg_class'::regclass and i.indexrelid = d.objid
join pg_catalog.pg_class ic on ic.oid = i.indexrelid
join pg_catalog.pg_class c on c.oid = i.indrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where c.oid <> d.own and c.relkind <> 't'
union
select 'column', c.relkind, n.nspname, c.relname, a.attname
from found d
join pg_catalog.pg_attrdef ad on d.classid = 'pg_catalog.pg_attrdef'::regclass and ad.oid = d.objid
join pg_catalog.pg_class c on c.oid = ad.adrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
join pg_catalog.pg_attribute a on a.attrelid = c.oid and a.attnum = ad.adnum
where c.oid <> d.own
  and not exists (select from target t where t.objid = c.oid and t.part = a.attnum)
union
select 'routine', p.prokind, n.nspname, p.proname, oidvectortypes(p.proargtypes)
from found d
join pg_catalog.pg_proc p on d.classid = 'pg_catalog.pg_proc'::regclass and p.oid = d.objid
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
union
select 'trigger', c.relkind, n.nspname, c.relname, g.tgname
from found d
join pg_catalog.pg_trigger g on d.classid = 'pg_catalog.pg_trigger'::regclass and g.oid = d.objid
join pg_catalog.pg_class c on c.oid = g.tgrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where not g.tgisinternal and c.oid <> d.own
union
select 'policy', c.relkind, n.nspname, c.relname, o.polname
from found d
join pg_catalog.pg_policy o on d.classid = 'pg_catalog.pg_policy'::regclass and o.oid = d.objid
join pg_catalog.pg_class c on c.oid = o.polrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where c.oid <> d.own
union
select 'type', t.typtype, n.nspname, t.typname, null
from found d
join pg_catalog.pg_type t on d.classid = 'pg_catalog.pg_type'::regclass and t.oid = d.objid
join pg_catalog.pg_namespace n on n.oid = t.typnamespace
where t.typtype in ('d', 'r', 'e') or (t.typtype = 'b' and t.typcategory <> 'A')
union
select 'publication', '', '', p.pubname, null
from found d
join pg_catalog.pg_publication_rel r
  on d.classid = 'pg_catalog.pg_publication_rel'::regclass and r.oid = d.objid
join pg_catalog.pg_publication p on p.oid = r.prpubid
order by 1, 3, 4, 5"
    )
}

fn dependent(row: Row) -> Option<Usage> {
    let code = row.text(1);
    let kind = match row.text(0) {
        "relation" => ObjectKind::Relation(relation_kind(code)),
        "column" => ObjectKind::Column,
        "constraint" => ObjectKind::Constraint,
        "foreign key" => ObjectKind::ForeignKey,
        "index" => ObjectKind::Index,
        "trigger" => ObjectKind::Trigger,
        "policy" => ObjectKind::Policy,
        "rule" => ObjectKind::Rule,
        "routine" => ObjectKind::Routine(routine_kind(code)),
        "sequence" => ObjectKind::Sequence,
        "type" => ObjectKind::Type(type_kind(code)),
        "publication" => ObjectKind::Publication,
        _ => return None,
    };
    let mut object = ObjectRef::new(kind, ObjectName::new(row.text(2), row.text(3)));
    object.detail = row.string(4);
    Some(Usage {
        object,
        evidence: Evidence::Dependency,
    })
}

/// The routines whose text has the name somewhere. The exact look is left to
/// [`in_body`].
fn bodies(object: &ObjectRef) -> Option<String> {
    let (name, table) = match object.kind {
        ObjectKind::Column => (object.detail.as_deref()?, Some(&object.name.name)),
        ObjectKind::Extension | ObjectKind::ForeignServer => return None,
        _ => (object.name.name.as_str(), None),
    };
    let contains = |name: &str| {
        let name = PostgresDialect.quote_literal(&name.to_lowercase());
        format!("strpos(lower(p.prosrc), {name}) > 0")
    };
    let table = table.map_or("true".to_owned(), |table| contains(table));
    Some(format!(
        "\
select n.nspname, p.proname, p.prokind, oidvectortypes(p.proargtypes), p.prosrc
from pg_catalog.pg_proc p
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
join pg_catalog.pg_language l on l.oid = p.prolang
where l.lanname not in ('c', 'internal') and {} and {table}
  and n.nspname not in ('pg_catalog', 'information_schema')
order by 1, 2, 4",
        contains(name)
    ))
}

fn in_body(object: &ObjectRef, row: Row, usages: &mut Vec<Usage>) {
    let kind = ObjectKind::Routine(routine_kind(row.text(2)));
    let name = ObjectName::new(row.text(0), row.text(1));
    let routine = ObjectRef::new(kind, name).with_detail(row.text(3));
    if routine == *object {
        return;
    }
    let (rules, body) = (PostgresDialect.lex_rules(), row.text(4));
    let schema = Some(object.name.schema.as_str());
    let found = match (object.kind, &object.detail) {
        (ObjectKind::Column, Some(column)) => {
            if mentions(body, rules, &object.name.name, schema).is_empty() {
                return;
            }
            mentions(body, rules, column, None)
        }
        _ => mentions(body, rules, &object.name.name, schema),
    };
    let mut last = 0;
    for mention in found {
        // Twice on a line is one place to look at.
        if mention.line != std::mem::replace(&mut last, mention.line) {
            usages.push(Usage {
                object: routine.clone(),
                evidence: Evidence::Text {
                    line: mention.line,
                    text: mention.text,
                },
            });
        }
    }
}
