//! For PostgreSQL 12 and later. `filter` is a condition on `n`, the schema.
//! The order of the columns is what [`build`](super::build) reads.

pub(super) const IS_SYSTEM: &str = "(n.nspname like 'pg\\_%' or n.nspname = 'information_schema')";

pub(super) const SCHEMAS: &str = "\
select n.oid, n.nspname, pg_get_userbyid(n.nspowner), obj_description(n.oid, 'pg_namespace'),
       (n.nspname like 'pg\\_%' or n.nspname = 'information_schema')
from pg_catalog.pg_namespace n
where n.nspname !~ '^pg_(toast|temp)'";

pub(super) const DATABASES: &str = "\
select datname, pg_get_userbyid(datdba), pg_encoding_to_char(encoding)
from pg_catalog.pg_database
where datallowconn and not datistemplate";

pub(super) const EXTENSIONS: &str = "\
select e.extname, e.extversion, n.nspname, obj_description(e.oid, 'pg_extension')
from pg_catalog.pg_extension e
join pg_catalog.pg_namespace n on n.oid = e.extnamespace";

pub(super) const ROLES: &str = "\
select r.rolname, r.rolcanlogin, r.rolsuper, r.rolcreatedb, r.rolcreaterole, r.rolinherit,
       r.rolreplication, r.rolbypassrls, r.rolconnlimit,
       array(select g.rolname from pg_catalog.pg_auth_members m
             join pg_catalog.pg_roles g on g.oid = m.roleid
             where m.member = r.oid order by 1)
from pg_catalog.pg_roles r";

/// The kinds of `pg_class` that are relations to us.
const RELATION_KINDS: &str = "c.relkind in ('r', 'p', 'v', 'm', 'f')";

pub(super) fn relations(filter: &str, definitions: bool) -> String {
    let definition = match definitions {
        true => "case when c.relkind in ('v', 'm') then pg_get_viewdef(c.oid) end",
        false => "null",
    };
    format!(
        "\
select n.nspname, c.oid, c.relname, c.relkind, pg_get_userbyid(c.relowner), d.description,
       c.relrowsecurity, case when c.relkind = 'p' then pg_get_partkeydef(c.oid) end,
       pn.nspname, p.relname,
       case when c.relispartition then pg_get_expr(c.relpartbound, c.oid) end,
       case when c.reltuples >= 0 and c.relkind in ('r', 'p', 'm') then c.reltuples::int8 end,
       {definition}
from pg_catalog.pg_class c
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
left join pg_catalog.pg_inherits i on c.relispartition and i.inhrelid = c.oid
left join pg_catalog.pg_class p on p.oid = i.inhparent
left join pg_catalog.pg_namespace pn on pn.oid = p.relnamespace
left join pg_catalog.pg_description d
       on d.objoid = c.oid and d.classoid = 'pg_catalog.pg_class'::regclass and d.objsubid = 0
where {RELATION_KINDS} and {filter}"
    )
}

pub(super) fn columns(filter: &str) -> String {
    format!(
        "\
select a.attrelid, a.attnum, a.attname, format_type(a.atttypid, a.atttypmod), a.atttypid,
       t.typtype, t.typcategory, not a.attnotnull, pg_get_expr(ad.adbin, ad.adrelid),
       a.attidentity, a.attgenerated,
       case when a.attcollation <> t.typcollation then quote_ident(co.collname) end,
       d.description
from pg_catalog.pg_attribute a
join pg_catalog.pg_class c on c.oid = a.attrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
join pg_catalog.pg_type t on t.oid = a.atttypid
left join pg_catalog.pg_attrdef ad on ad.adrelid = a.attrelid and ad.adnum = a.attnum
left join pg_catalog.pg_collation co on co.oid = a.attcollation
left join pg_catalog.pg_description d
       on d.objoid = c.oid and d.classoid = 'pg_catalog.pg_class'::regclass
      and d.objsubid = a.attnum
where a.attnum > 0 and not a.attisdropped and {RELATION_KINDS} and {filter}
order by a.attrelid, a.attnum"
    )
}

pub(super) fn constraints(filter: &str) -> String {
    let names = |numbers: &str, table: &str| {
        format!(
            "array(select a.attname from unnest(o.{numbers}) with ordinality k (number, place)
              join pg_catalog.pg_attribute a on a.attrelid = o.{table} and a.attnum = k.number
              order by k.place)"
        )
    };
    let (columns, referenced) = (names("conkey", "conrelid"), names("confkey", "confrelid"));
    format!(
        "\
select o.conrelid, o.conname, o.contype, {columns}, pg_get_constraintdef(o.oid),
       o.condeferrable, o.condeferred, o.convalidated,
       fn.nspname, f.relname, case when o.contype = 'f' then {referenced} end,
       o.confupdtype, o.confdeltype
from pg_catalog.pg_constraint o
join pg_catalog.pg_class c on c.oid = o.conrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
left join pg_catalog.pg_class f on f.oid = o.confrelid
left join pg_catalog.pg_namespace fn on fn.oid = f.relnamespace
where o.contype in ('p', 'u', 'c', 'x', 'f') and {filter}"
    )
}

pub(super) fn indexes(filter: &str) -> String {
    format!(
        "\
select i.indrelid, x.oid, x.relname, am.amname, i.indisunique, i.indisprimary, i.indisvalid,
       i.indkey, i.indnkeyatts, pg_get_indexdef(x.oid)
from pg_catalog.pg_index i
join pg_catalog.pg_class x on x.oid = i.indexrelid
join pg_catalog.pg_am am on am.oid = x.relam
join pg_catalog.pg_class c on c.oid = i.indrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where {RELATION_KINDS} and {filter}"
    )
}

pub(super) fn triggers(filter: &str) -> String {
    format!(
        "\
select g.tgrelid, g.tgname, g.tgenabled <> 'D', fn.nspname, f.proname, pg_get_triggerdef(g.oid)
from pg_catalog.pg_trigger g
join pg_catalog.pg_class c on c.oid = g.tgrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
join pg_catalog.pg_proc f on f.oid = g.tgfoid
join pg_catalog.pg_namespace fn on fn.oid = f.pronamespace
where not g.tgisinternal and {filter}"
    )
}

pub(super) fn policies(filter: &str) -> String {
    format!(
        "\
select c.oid, p.policyname, p.cmd, p.permissive = 'PERMISSIVE', p.roles, p.qual, p.with_check
from pg_catalog.pg_policies p
join pg_catalog.pg_namespace n on n.nspname = p.schemaname
join pg_catalog.pg_class c on c.relnamespace = n.oid and c.relname = p.tablename
where {filter}"
    )
}

pub(super) fn routines(filter: &str, definitions: bool) -> String {
    let definition = match definitions {
        true => "case when p.prokind in ('f', 'p', 'w') then pg_get_functiondef(p.oid) end",
        false => "null",
    };
    format!(
        "\
select n.nspname, p.oid, p.proname, p.prokind, pg_get_userbyid(p.proowner),
       pg_get_function_arguments(p.oid), oidvectortypes(p.proargtypes),
       pg_get_function_result(p.oid), l.lanname, d.description, {definition}
from pg_catalog.pg_proc p
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
join pg_catalog.pg_language l on l.oid = p.prolang
left join pg_catalog.pg_description d
       on d.objoid = p.oid and d.classoid = 'pg_catalog.pg_proc'::regclass
where {filter}"
    )
}

pub(super) fn sequences(filter: &str) -> String {
    format!(
        "\
select n.nspname, c.oid, c.relname, pg_get_userbyid(c.relowner), format_type(s.seqtypid, null),
       s.seqstart, s.seqmin, s.seqmax, s.seqincrement, s.seqcache, s.seqcycle,
       tn.nspname, t.relname, a.attname, obj_description(c.oid, 'pg_class')
from pg_catalog.pg_sequence s
join pg_catalog.pg_class c on c.oid = s.seqrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
left join pg_catalog.pg_depend dep
       on dep.classid = 'pg_catalog.pg_class'::regclass and dep.objid = c.oid
      and dep.refclassid = 'pg_catalog.pg_class'::regclass and dep.refobjsubid > 0
      and dep.deptype in ('a', 'i')
left join pg_catalog.pg_class t on t.oid = dep.refobjid
left join pg_catalog.pg_namespace tn on tn.oid = t.relnamespace
left join pg_catalog.pg_attribute a on a.attrelid = t.oid and a.attnum = dep.refobjsubid
where {filter}"
    )
}

/// Leaves out what comes along with something else: arrays, multiranges, and
/// the row types of tables.
pub(super) fn types(filter: &str) -> String {
    let fields = "from pg_catalog.pg_attribute a
              where a.attrelid = t.typrelid and a.attnum > 0 and not a.attisdropped
              order by a.attnum";
    let checks = "from pg_catalog.pg_constraint o
              where o.contypid = t.oid and o.contype = 'c' order by o.conname";
    format!(
        "\
select n.nspname, t.oid, t.typname, t.typtype, pg_get_userbyid(t.typowner),
       obj_description(t.oid, 'pg_type'),
       case when t.typtype = 'e' then
         array(select e.enumlabel from pg_catalog.pg_enum e
               where e.enumtypid = t.oid order by e.enumsortorder) end,
       case when t.typtype = 'c' then array(select a.attname {fields}) end,
       case when t.typtype = 'c' then
         array(select format_type(a.atttypid, a.atttypmod) {fields}) end,
       case when t.typtype = 'd' then format_type(t.typbasetype, t.typtypmod) end,
       not t.typnotnull, t.typdefault,
       case when t.typtype = 'd' then array(select o.conname {checks}) end,
       case when t.typtype = 'd' then array(select pg_get_constraintdef(o.oid) {checks}) end
from pg_catalog.pg_type t
join pg_catalog.pg_namespace n on n.oid = t.typnamespace
left join pg_catalog.pg_class c on c.oid = t.typrelid
where (t.typtype in ('e', 'd', 'r') or (t.typtype = 'b' and t.typcategory <> 'A')
       or (t.typtype = 'c' and c.relkind = 'c')) and t.typisdefined and {filter}"
    )
}

/// Keys that find at most one row at any moment and are never NULL, the
/// primary key first. A key on only some rows, or on expressions, doesn't.
pub(super) fn keys(table: u32) -> String {
    format!(
        "\
select array(select a.attname
             from unnest(i.indkey::int2[]) with ordinality k (number, place)
             join pg_catalog.pg_attribute a on a.attrelid = i.indrelid and a.attnum = k.number
             where k.place <= i.indnkeyatts order by k.place)
from pg_catalog.pg_index i
where i.indrelid = {table} and i.indisunique and i.indisvalid and i.indpred is null
  and not exists (
    select from unnest(i.indkey::int2[]) with ordinality k (number, place)
    left join pg_catalog.pg_attribute a on a.attrelid = i.indrelid and a.attnum = k.number
    where k.place <= i.indnkeyatts and (a.attnotnull is not true))
order by not i.indisprimary, i.indnkeyatts, i.indexrelid"
    )
}

/// Foreign keys that point at a table, as [`constraints`] gives them, with
/// their own table at the end. Those that partitions inherit are left out.
pub(super) fn references(table: u32) -> String {
    let own = constraints(&format!(
        "o.confrelid = {table} and o.contype = 'f' and o.conparentid = 0"
    ));
    own.replacen(
        "o.confupdtype, o.confdeltype",
        "o.confupdtype, o.confdeltype, n.nspname, c.relname",
        1,
    )
}

/// For each column its number, whether this user may change it, and the labels
/// if it is an enum or a domain over one.
pub(super) fn column_details(table: u32) -> String {
    format!(
        "\
select a.attname, has_column_privilege(a.attrelid, a.attnum, 'update'),
       case when 'e' in (t.typtype, b.typtype) then
         array(select e.enumlabel from pg_catalog.pg_enum e
               where e.enumtypid in (t.oid, b.oid) order by e.enumsortorder) end
from pg_catalog.pg_attribute a
join pg_catalog.pg_type t on t.oid = a.atttypid
left join pg_catalog.pg_type b on b.oid = t.typbasetype
where a.attrelid = {table} and a.attnum > 0 and not a.attisdropped"
    )
}

pub(super) fn table_privileges(table: u32) -> String {
    format!(
        "select has_table_privilege({table}, 'insert') or has_any_column_privilege({table}, 'insert'), \
         has_table_privilege({table}, 'delete')"
    )
}
