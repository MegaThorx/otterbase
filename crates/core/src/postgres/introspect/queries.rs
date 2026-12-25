//! For PostgreSQL 12 and later. The order of the columns is what
//! [`build`](super::build) reads. The schema is always `n`.

use super::scope::Scope;

pub(super) const IS_SYSTEM: &str = "(n.nspname like 'pg\\_%' or n.nspname = 'information_schema')";

pub(super) fn schemas() -> String {
    let privileges = privileges("n.nspacl", "n", "n.nspowner");
    let extension = extension("pg_namespace", "n.oid");
    format!(
        "\
select n.oid, n.nspname, pg_get_userbyid(n.nspowner), obj_description(n.oid, 'pg_namespace'),
       {IS_SYSTEM}, {privileges}, xe.extname
from pg_catalog.pg_namespace n
{extension}
where n.nspname !~ '^pg_(toast|temp)'"
    )
}

pub(super) fn databases(major: u32) -> String {
    // The settings of the C library, of ICU, and of the built-in provider
    // moved around between versions.
    let locale = match major {
        ..15 => "null, null",
        15 | 16 => "d.datlocprovider, d.daticulocale",
        _ => "d.datlocprovider, d.datlocale",
    };
    let privileges = privileges("d.datacl", "d", "d.datdba");
    format!(
        "\
select d.datname, pg_get_userbyid(d.datdba), pg_encoding_to_char(d.encoding),
       shobj_description(d.oid, 'pg_database'), d.datcollate, d.datctype, {locale},
       case when t.spcname <> 'pg_default' then t.spcname end, d.datconnlimit,
       (select s.setconfig from pg_catalog.pg_db_role_setting s
        where s.setdatabase = d.oid and s.setrole = 0),
       {privileges}, d.datname = current_database()
from pg_catalog.pg_database d
join pg_catalog.pg_tablespace t on t.oid = d.dattablespace
where d.datallowconn and not d.datistemplate"
    )
}

pub(super) const EXTENSIONS: &str = "\
select e.extname, e.extversion, n.nspname, obj_description(e.oid, 'pg_extension')
from pg_catalog.pg_extension e
join pg_catalog.pg_namespace n on n.oid = e.extnamespace";

pub(super) const AVAILABLE_EXTENSIONS: &str = "\
select name, default_version, '', comment
from pg_catalog.pg_available_extensions
where installed_version is null";

pub(super) fn roles(major: u32) -> String {
    // Whether a member inherits was a matter of the member alone before 16.
    let details = match major {
        ..16 => "m.admin_option::text || ',,'",
        _ => "m.admin_option::text || ',' || m.inherit_option::text || ',' || m.set_option::text",
    };
    format!(
        "\
select r.rolname, r.rolcanlogin, r.rolsuper, r.rolcreatedb, r.rolcreaterole, r.rolinherit,
       r.rolreplication, r.rolbypassrls, r.rolconnlimit,
       array(select {details} || ',' || g.rolname from pg_catalog.pg_auth_members m
             join pg_catalog.pg_roles g on g.oid = m.roleid
             where m.member = r.oid order by g.rolname),
       r.rolvaliduntil,
       (select s.setconfig from pg_catalog.pg_db_role_setting s
        where s.setdatabase = 0 and s.setrole = r.oid),
       shobj_description(r.oid, 'pg_authid')
from pg_catalog.pg_roles r"
    )
}

pub(super) fn foreign_servers() -> String {
    let privileges = privileges("s.srvacl", "S", "s.srvowner");
    format!(
        "\
select s.srvname, pg_get_userbyid(s.srvowner), w.fdwname, s.srvtype, s.srvversion, s.srvoptions,
       obj_description(s.oid, 'pg_foreign_server'), {privileges}
from pg_catalog.pg_foreign_server s
join pg_catalog.pg_foreign_data_wrapper w on w.oid = s.srvfdw"
    )
}

pub(super) fn publications(major: u32) -> String {
    let table = "quote_ident(tn.nspname) || '.' || quote_ident(t.relname)";
    let from = "from pg_catalog.pg_publication_rel r
             join pg_catalog.pg_class t on t.oid = r.prrelid
             join pg_catalog.pg_namespace tn on tn.oid = t.relnamespace
             where r.prpubid = p.oid order by tn.nspname, t.relname";
    let contents = match major {
        ..15 => format!("array(select 'TABLE ' || {table} {from})"),
        _ => format!(
            "array(select 'TABLES IN SCHEMA ' || quote_ident(tn.nspname)
             from pg_catalog.pg_publication_namespace r
             join pg_catalog.pg_namespace tn on tn.oid = r.pnnspid
             where r.pnpubid = p.oid order by tn.nspname)
       || array(select 'TABLE ' || {table}
             || coalesce(' (' || (select string_agg(quote_ident(a.attname), ', ' order by a.attnum)
                from pg_catalog.pg_attribute a
                where a.attrelid = t.oid and a.attnum = any (r.prattrs)) || ')', '')
             || coalesce(' WHERE (' || pg_get_expr(r.prqual, r.prrelid) || ')', '') {from})"
        ),
    };
    let via_root = if major < 13 { "false" } else { "p.pubviaroot" };
    format!(
        "\
select p.pubname, pg_get_userbyid(p.pubowner), p.puballtables, {contents},
       p.pubinsert, p.pubupdate, p.pubdelete, p.pubtruncate, {via_root},
       obj_description(p.oid, 'pg_publication')
from pg_catalog.pg_publication p"
    )
}

/// The kinds of `pg_class` that are relations to us.
pub(super) const RELATION_KINDS: &str = "c.relkind in ('r', 'p', 'v', 'm', 'f')";

/// What an access list adds to the usual rights, and what it takes away, as
/// `+-SELECT:role`. A star in second place means the right can be handed on.
fn privileges(acl: &str, kind: &str, owner: &str) -> String {
    let explode = |acl: &str| {
        format!(
            "select case when g.is_grantable then '*' else '-' end || g.privilege_type || ':'
                 || case when g.grantee = 0 then '' else pg_get_userbyid(g.grantee) end
          from aclexplode({acl}) g"
        )
    };
    let (acl_rows, default) = (
        explode(acl),
        explode(&format!("acldefault('{kind}', {owner})")),
    );
    format!(
        "case when {acl} is not null then array(
         select '+' || u.x from ({acl_rows} except {default}) u (x)
         union all select '-' || u.x from ({default} except {acl_rows}) u (x)) end"
    )
}

/// Joins the extension an object came with as `xe`.
fn extension(class: &str, id: &str) -> String {
    format!(
        "left join pg_catalog.pg_depend xd
       on xd.classid = 'pg_catalog.{class}'::regclass and xd.objid = {id} and xd.objsubid = 0
      and xd.refclassid = 'pg_catalog.pg_extension'::regclass and xd.deptype = 'e'
left join pg_catalog.pg_extension xe on xe.oid = xd.refobjid"
    )
}

pub(super) fn relations(scope: &Scope) -> String {
    let definition = match scope.definitions {
        true => "case when c.relkind in ('v', 'm') then pg_get_viewdef(c.oid) end",
        false => "null",
    };
    let privileges = privileges("c.relacl", "r", "c.relowner");
    let extension = extension("pg_class", "c.oid");
    let filter = &scope.relations;
    format!(
        "\
select n.nspname, c.oid, c.relname, c.relkind, pg_get_userbyid(c.relowner), d.description,
       c.relrowsecurity, case when c.relkind = 'p' then pg_get_partkeydef(c.oid) end,
       pn.nspname, p.relname,
       case when c.relispartition then pg_get_expr(c.relpartbound, c.oid) end,
       case when c.reltuples >= 0 and c.relkind in ('r', 'p', 'm') then c.reltuples::int8 end,
       {definition},
       c.relpersistence = 'u', c.relforcerowsecurity,
       case when c.relkind in ('r', 'p', 'm') then c.relreplident else 'd' end,
       case when c.relreplident = 'i' then
         (select ic.relname from pg_catalog.pg_index i
          join pg_catalog.pg_class ic on ic.oid = i.indexrelid
          where i.indrelid = c.oid and i.indisreplident) end,
       c.reloptions || array(select 'toast.' || o from pg_catalog.pg_class tc, unnest(tc.reloptions) o
                             where tc.oid = c.reltoastrelid),
       ts.spcname, case when am.amname <> 'heap' then am.amname end,
       case when c.reloftype <> 0 then format_type(c.reloftype, null) end,
       c.relkind = 'm' and not c.relispopulated,
       fs.srvname, ft.ftoptions, {privileges}, xe.extname
from pg_catalog.pg_class c
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
left join pg_catalog.pg_inherits i on c.relispartition and i.inhrelid = c.oid
left join pg_catalog.pg_class p on p.oid = i.inhparent
left join pg_catalog.pg_namespace pn on pn.oid = p.relnamespace
left join pg_catalog.pg_description d
       on d.objoid = c.oid and d.classoid = 'pg_catalog.pg_class'::regclass and d.objsubid = 0
left join pg_catalog.pg_tablespace ts on ts.oid = c.reltablespace
left join pg_catalog.pg_am am on am.oid = c.relam
left join pg_catalog.pg_foreign_table ft on ft.ftrelid = c.oid
left join pg_catalog.pg_foreign_server fs on fs.oid = ft.ftserver
{extension}
where {RELATION_KINDS} and {filter}"
    )
}

/// The parents of tables that inherit in the old way.
pub(super) fn parents(scope: &Scope) -> String {
    let filter = &scope.relations;
    format!(
        "\
select i.inhrelid, pn.nspname, p.relname
from pg_catalog.pg_inherits i
join pg_catalog.pg_class c on c.oid = i.inhrelid and not c.relispartition
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
join pg_catalog.pg_class p on p.oid = i.inhparent
join pg_catalog.pg_namespace pn on pn.oid = p.relnamespace
where {RELATION_KINDS} and {filter}
order by i.inhrelid, i.inhseqno"
    )
}

pub(super) fn columns(scope: &Scope) -> String {
    let compression = match scope.major {
        ..14 => "null",
        _ => "case a.attcompression when 'p' then 'pglz' when 'l' then 'lz4' end",
    };
    // Before 18 the server only knew whether there is such a rule.
    let (not_null, join_not_null) = match scope.major {
        ..18 => ("null, null, null, null", ""),
        _ => (
            "nn.conname, nn.connoinherit, not nn.convalidated, not nn.conislocal",
            "left join pg_catalog.pg_constraint nn
       on nn.conrelid = a.attrelid and nn.contype = 'n' and nn.conkey[1] = a.attnum",
        ),
    };
    // Since 15.20, 16.16, 17.12, and 18.7 the server notes a number of its own
    // among the options. It differs in every table, and nobody can set it.
    let options = r"array(select o from unnest(a.attoptions) o where o not like 'pg\_attver=%')";
    let privileges = privileges("a.attacl", "c", "c.relowner");
    let filter = &scope.relations;
    format!(
        "\
select a.attrelid, a.attnum, a.attname, format_type(a.atttypid, a.atttypmod), a.atttypid,
       t.typtype, t.typcategory, not a.attnotnull, pg_get_expr(ad.adbin, ad.adrelid),
       a.attidentity, a.attgenerated,
       case when a.attcollation <> t.typcollation then {COLLATION} end,
       d.description, a.attinhcount > 0 and not a.attislocal, {not_null},
       case when a.attstorage <> t.typstorage and c.relkind in ('r', 'p', 'm', 'f') then
         case a.attstorage when 'p' then 'PLAIN' when 'e' then 'EXTERNAL'
                           when 'm' then 'MAIN' else 'EXTENDED' end end,
       {compression}, case when a.attstattarget >= 0 then a.attstattarget end,
       {options}, a.attfdwoptions, {privileges}
from pg_catalog.pg_attribute a
join pg_catalog.pg_class c on c.oid = a.attrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
join pg_catalog.pg_type t on t.oid = a.atttypid
left join pg_catalog.pg_attrdef ad on ad.adrelid = a.attrelid and ad.adnum = a.attnum
left join pg_catalog.pg_collation co on co.oid = a.attcollation
left join pg_catalog.pg_description d
       on d.objoid = c.oid and d.classoid = 'pg_catalog.pg_class'::regclass
      and d.objsubid = a.attnum
{join_not_null}
where a.attnum > 0 and not a.attisdropped and {RELATION_KINDS} and {filter}
order by a.attrelid, a.attnum"
    )
}

/// The name of the collation `co`.
const COLLATION: &str = "case co.collnamespace when 'pg_catalog'::regnamespace then ''
         else quote_ident(co.collnamespace::regnamespace::name) || '.' end || quote_ident(co.collname)";

pub(super) fn constraints(scope: &Scope) -> String {
    let names = |numbers: &str, table: &str| {
        format!(
            "array(select a.attname from unnest(o.{numbers}) with ordinality k (number, place)
              join pg_catalog.pg_attribute a on a.attrelid = o.{table} and a.attnum = k.number
              order by k.place)"
        )
    };
    let (columns, referenced) = (names("conkey", "conrelid"), names("confkey", "confrelid"));
    let filter = &scope.relations;
    // A foreign key to a partitioned table has a copy for each partition it
    // points at. Those are left out.
    format!(
        "\
select o.conrelid, o.conname, o.contype, {columns}, pg_get_constraintdef(o.oid),
       o.condeferrable, o.condeferred, o.convalidated,
       fn.nspname, f.relname, case when o.contype = 'f' then {referenced} end,
       o.confupdtype, o.confdeltype,
       o.conparentid <> 0 or not o.conislocal, d.description
from pg_catalog.pg_constraint o
join pg_catalog.pg_class c on c.oid = o.conrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
left join pg_catalog.pg_class f on f.oid = o.confrelid
left join pg_catalog.pg_namespace fn on fn.oid = f.relnamespace
left join pg_catalog.pg_constraint po on po.oid = o.conparentid
left join pg_catalog.pg_description d
       on d.objoid = o.oid and d.classoid = 'pg_catalog.pg_constraint'::regclass
where o.contype in ('p', 'u', 'c', 'x', 'f') and po.conrelid is distinct from o.conrelid
  and {filter}"
    )
}

pub(super) fn indexes(scope: &Scope) -> String {
    let filter = &scope.relations;
    let distinct = if scope.major < 15 {
        "false"
    } else {
        "i.indnullsnotdistinct"
    };
    // An operator class with parameters is left as it stands.
    let keys = format!(
        "array(select pg_get_indexdef(x.oid, k.place::int, false)
            from unnest(i.indkey::int2[]) with ordinality k (number, place)
            where k.place <= i.indnkeyatts order by k.place),
       array(select case when co.oid is null or co.oid = coalesce(ca.attcollation, kt.typcollation)
                    then '' else {COLLATION} end
            from unnest(i.indcollation::oid[]) with ordinality o (id, place)
            join pg_catalog.pg_attribute ka on ka.attrelid = x.oid and ka.attnum = o.place
            join pg_catalog.pg_type kt on kt.oid = ka.atttypid
            left join pg_catalog.pg_collation co on co.oid = o.id
            left join pg_catalog.pg_attribute ca on ca.attrelid = i.indrelid and ca.attnum > 0
                  and ca.attnum = i.indkey[o.place - 1]
            order by o.place),
       array(select case when oc.opcdefault then '' else
                    case oc.opcnamespace when 'pg_catalog'::regnamespace then ''
                         else quote_ident(oc.opcnamespace::regnamespace::name) || '.' end
                    || quote_ident(oc.opcname) end
            from unnest(i.indclass::oid[]) with ordinality o (id, place)
            join pg_catalog.pg_opclass oc on oc.oid = o.id order by o.place),
       i.indoption, pg_get_expr(i.indpred, i.indrelid), {distinct}"
    );
    // The definition of a partitioned index says ONLY, which would leave out
    // the partitions.
    format!(
        "\
select i.indrelid, x.oid, x.relname, am.amname, i.indisunique, i.indisprimary, i.indisvalid,
       i.indkey, i.indnkeyatts,
       case x.relkind when 'I' then
         replace(pg_get_indexdef(x.oid), 'INDEX ' || quote_ident(x.relname) || ' ON ONLY ',
                 'INDEX ' || quote_ident(x.relname) || ' ON ')
       else pg_get_indexdef(x.oid) end,
       o.oid is not null, x.relispartition, i.indisclustered, x.reloptions, ts.spcname,
       d.description, {keys}
from pg_catalog.pg_index i
join pg_catalog.pg_class x on x.oid = i.indexrelid
join pg_catalog.pg_am am on am.oid = x.relam
join pg_catalog.pg_class c on c.oid = i.indrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
left join pg_catalog.pg_constraint o
       on o.conindid = x.oid and o.conrelid = c.oid and o.contype in ('p', 'u', 'x')
left join pg_catalog.pg_tablespace ts on ts.oid = x.reltablespace
left join pg_catalog.pg_description d
       on d.objoid = x.oid and d.classoid = 'pg_catalog.pg_class'::regclass and d.objsubid = 0
where {RELATION_KINDS} and {filter}"
    )
}

pub(super) fn triggers(scope: &Scope) -> String {
    let inherited = if scope.major < 13 {
        "false"
    } else {
        "g.tgparentid <> 0"
    };
    let filter = &scope.relations;
    format!(
        "\
select g.tgrelid, g.tgname, g.tgenabled <> 'D', fn.nspname, f.proname, pg_get_triggerdef(g.oid),
       g.tgenabled, {inherited}, obj_description(g.oid, 'pg_trigger')
from pg_catalog.pg_trigger g
join pg_catalog.pg_class c on c.oid = g.tgrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
join pg_catalog.pg_proc f on f.oid = g.tgfoid
join pg_catalog.pg_namespace fn on fn.oid = f.pronamespace
where not g.tgisinternal and {filter}"
    )
}

pub(super) fn policies(scope: &Scope) -> String {
    let filter = &scope.relations;
    format!(
        "\
select o.polrelid, o.polname,
       case o.polcmd when 'r' then 'SELECT' when 'a' then 'INSERT' when 'w' then 'UPDATE'
                     when 'd' then 'DELETE' else 'ALL' end,
       o.polpermissive,
       case when o.polroles = '{{0}}' then array['public'::name]
            else array(select r.rolname from pg_catalog.pg_roles r
                       where r.oid = any (o.polroles) order by 1) end,
       pg_get_expr(o.polqual, o.polrelid), pg_get_expr(o.polwithcheck, o.polrelid),
       obj_description(o.oid, 'pg_policy')
from pg_catalog.pg_policy o
join pg_catalog.pg_class c on c.oid = o.polrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where {filter}"
    )
}

pub(super) fn rules(scope: &Scope) -> String {
    let filter = &scope.relations;
    format!(
        "\
select r.ev_class, r.rulename, r.ev_enabled, pg_get_ruledef(r.oid),
       obj_description(r.oid, 'pg_rewrite')
from pg_catalog.pg_rewrite r
join pg_catalog.pg_class c on c.oid = r.ev_class
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where r.rulename <> '_RETURN' and {filter}"
    )
}

pub(super) fn statistics(scope: &Scope) -> String {
    let filter = &scope.relations;
    format!(
        "\
select s.stxrelid, sn.nspname, s.stxname, pg_get_statisticsobjdef(s.oid),
       obj_description(s.oid, 'pg_statistic_ext')
from pg_catalog.pg_statistic_ext s
join pg_catalog.pg_namespace sn on sn.oid = s.stxnamespace
join pg_catalog.pg_class c on c.oid = s.stxrelid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where {filter}"
    )
}

pub(super) fn routines(scope: &Scope) -> String {
    let definition = match scope.definitions {
        true => format!(
            "case when p.prokind in ('f', 'p', 'w') then pg_get_functiondef(p.oid)
            when p.prokind = 'a' then {AGGREGATE} end"
        ),
        false => "null".to_owned(),
    };
    let privileges = privileges("p.proacl", "f", "p.proowner");
    let extension = extension("pg_proc", "p.oid");
    let filter = &scope.routines;
    format!(
        "\
select n.nspname, p.oid, p.proname, p.prokind, pg_get_userbyid(p.proowner),
       pg_get_function_arguments(p.oid), oidvectortypes(p.proargtypes),
       pg_get_function_result(p.oid), l.lanname, d.description, {definition},
       {privileges}, xe.extname
from pg_catalog.pg_proc p
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
join pg_catalog.pg_language l on l.oid = p.prolang
left join pg_catalog.pg_aggregate ag on ag.aggfnoid = p.oid
left join pg_catalog.pg_description d
       on d.objoid = p.oid and d.classoid = 'pg_catalog.pg_proc'::regclass
{extension}
where {filter} and not exists (
  -- The constructors of a range come and go with its type.
  select from pg_catalog.pg_depend i where i.classid = 'pg_catalog.pg_proc'::regclass
    and i.objid = p.oid and i.deptype = 'i' and i.refclassid = 'pg_catalog.pg_type'::regclass)"
    )
}

/// The server has no function that writes the definition of an aggregate.
const AGGREGATE: &str = "\
'CREATE AGGREGATE ' || quote_ident(n.nspname) || '.' || quote_ident(p.proname) || '('
         || case when p.pronargs = 0 then '*' else pg_get_function_arguments(p.oid) end || E') (\\n    '
         || array_to_string(array[
           'SFUNC = ' || ag.aggtransfn,
           'STYPE = ' || format_type(ag.aggtranstype, null),
           'SSPACE = ' || nullif(ag.aggtransspace, 0),
           'FINALFUNC = ' || nullif(ag.aggfinalfn, 0)::regproc,
           case when ag.aggfinalextra then 'FINALFUNC_EXTRA' end,
           case when ag.aggfinalfn <> 0
                 and ag.aggfinalmodify <> case ag.aggkind when 'n' then 'r' else 'w' end
             then 'FINALFUNC_MODIFY = ' || case ag.aggfinalmodify when 'r' then 'READ_ONLY'
                  when 's' then 'SHAREABLE' else 'READ_WRITE' end end,
           'COMBINEFUNC = ' || nullif(ag.aggcombinefn, 0)::regproc,
           'SERIALFUNC = ' || nullif(ag.aggserialfn, 0)::regproc,
           'DESERIALFUNC = ' || nullif(ag.aggdeserialfn, 0)::regproc,
           'INITCOND = ' || quote_literal(ag.agginitval),
           'MSFUNC = ' || nullif(ag.aggmtransfn, 0)::regproc,
           'MINVFUNC = ' || nullif(ag.aggminvtransfn, 0)::regproc,
           case when ag.aggmtranstype <> 0 then 'MSTYPE = ' || format_type(ag.aggmtranstype, null) end,
           'MSSPACE = ' || nullif(ag.aggmtransspace, 0),
           'MFINALFUNC = ' || nullif(ag.aggmfinalfn, 0)::regproc,
           case when ag.aggmfinalextra then 'MFINALFUNC_EXTRA' end,
           case when ag.aggmfinalfn <> 0
                 and ag.aggmfinalmodify <> case ag.aggkind when 'n' then 'r' else 'w' end
             then 'MFINALFUNC_MODIFY = ' || case ag.aggmfinalmodify when 'r' then 'READ_ONLY'
                  when 's' then 'SHAREABLE' else 'READ_WRITE' end end,
           'MINITCOND = ' || quote_literal(ag.aggminitval),
           (select 'SORTOP = OPERATOR(' || quote_ident(sn.nspname) || '.' || so.oprname || ')'
            from pg_catalog.pg_operator so
            join pg_catalog.pg_namespace sn on sn.oid = so.oprnamespace where so.oid = ag.aggsortop),
           case p.proparallel when 's' then 'PARALLEL = SAFE'
                              when 'r' then 'PARALLEL = RESTRICTED' end,
           case when ag.aggkind = 'h' then 'HYPOTHETICAL' end
         ], E',\\n    ') || E'\\n)'";

pub(super) fn sequences(scope: &Scope) -> String {
    let privileges = privileges("c.relacl", "s", "c.relowner");
    let extension = extension("pg_class", "c.oid");
    let filter = &scope.sequences;
    format!(
        "\
select n.nspname, c.oid, c.relname, pg_get_userbyid(c.relowner), format_type(s.seqtypid, null),
       s.seqstart, s.seqmin, s.seqmax, s.seqincrement, s.seqcache, s.seqcycle,
       tn.nspname, t.relname, a.attname, obj_description(c.oid, 'pg_class'),
       coalesce(dep.deptype = 'i', false), c.relpersistence = 'u', {privileges}, xe.extname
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
{extension}
where {filter}"
    )
}

/// Leaves out what comes along with something else: arrays, multiranges, and
/// the row types of tables.
pub(super) fn types(scope: &Scope) -> String {
    let fields = "from pg_catalog.pg_attribute a
              join pg_catalog.pg_type ft on ft.oid = a.atttypid
              left join pg_catalog.pg_collation co
                     on co.oid = a.attcollation and a.attcollation <> ft.typcollation
              where a.attrelid = t.typrelid and a.attnum > 0 and not a.attisdropped
              order by a.attnum";
    let checks = "from pg_catalog.pg_constraint o
              where o.contypid = t.oid and o.contype = 'c' order by o.conname";
    let multirange = match scope.major {
        ..14 => "null",
        _ => {
            "(select 'MULTIRANGE_TYPE_NAME = ' || quote_ident(mn.nspname) || '.' || quote_ident(m.typname)
            from pg_catalog.pg_type m join pg_catalog.pg_namespace mn on mn.oid = m.typnamespace
            where m.oid = rg.rngmultitypid)"
        }
    };
    let subscript = match scope.major {
        ..14 => "null",
        _ => "'SUBSCRIPT = ' || nullif(t.typsubscript, 0)::regproc",
    };
    let privileges = privileges("t.typacl", "T", "t.typowner");
    let extension = extension("pg_type", "t.oid");
    let filter = &scope.types;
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
       case when t.typtype = 'd' then array(select pg_get_constraintdef(o.oid) {checks}) end,
       case when t.typtype = 'c' then array(select
         case when co.oid is null then '' else {COLLATION} end {fields}) end,
       case when t.typtype = 'c' then
         array(select coalesce(col_description(a.attrelid, a.attnum), '') {fields}) end,
       (select {COLLATION} from pg_catalog.pg_collation co
        join pg_catalog.pg_type bt on bt.oid = t.typbasetype
        where t.typtype = 'd' and co.oid = t.typcollation and t.typcollation <> bt.typcollation),
       case t.typtype when 'r' then array_remove(array[
           'SUBTYPE = ' || format_type(rg.rngsubtype, null),
           (select 'SUBTYPE_OPCLASS = ' || quote_ident(ocn.nspname) || '.' || quote_ident(oc.opcname)
            from pg_catalog.pg_opclass oc
            join pg_catalog.pg_namespace ocn on ocn.oid = oc.opcnamespace
            where oc.oid = rg.rngsubopc and not oc.opcdefault),
           (select 'COLLATION = ' || {COLLATION} from pg_catalog.pg_collation co
            join pg_catalog.pg_type st on st.oid = rg.rngsubtype
            where co.oid = rg.rngcollation and rg.rngcollation <> st.typcollation),
           'CANONICAL = ' || nullif(rg.rngcanonical, 0)::regproc,
           'SUBTYPE_DIFF = ' || nullif(rg.rngsubdiff, 0)::regproc,
           {multirange}], null)
       when 'b' then array_remove(array[
           'INPUT = ' || t.typinput::regproc, 'OUTPUT = ' || t.typoutput::regproc,
           'RECEIVE = ' || nullif(t.typreceive, 0)::regproc, 'SEND = ' || nullif(t.typsend, 0)::regproc,
           'TYPMOD_IN = ' || nullif(t.typmodin, 0)::regproc, 'TYPMOD_OUT = ' || nullif(t.typmodout, 0)::regproc,
           'ANALYZE = ' || nullif(t.typanalyze, 0)::regproc, {subscript},
           'INTERNALLENGTH = ' || case t.typlen when -1 then 'VARIABLE' else t.typlen::text end,
           case when t.typbyval then 'PASSEDBYVALUE' end,
           'ALIGNMENT = ' || case t.typalign when 'c' then 'char' when 's' then 'int2'
                                             when 'i' then 'int4' else 'double' end,
           'STORAGE = ' || case t.typstorage when 'p' then 'plain' when 'e' then 'external'
                                             when 'm' then 'main' else 'extended' end,
           'CATEGORY = ' || quote_literal(t.typcategory::text),
           case when t.typispreferred then 'PREFERRED = true' end,
           'DEFAULT = ' || quote_literal(t.typdefault),
           'ELEMENT = ' || case when t.typelem <> 0 then format_type(t.typelem, null) end,
           case when t.typcollation <> 0 then 'COLLATABLE = true' end], null) end,
       {privileges}, xe.extname
from pg_catalog.pg_type t
join pg_catalog.pg_namespace n on n.oid = t.typnamespace
left join pg_catalog.pg_class c on c.oid = t.typrelid
left join pg_catalog.pg_range rg on rg.rngtypid = t.oid
{extension}
where (t.typtype in ('e', 'd', 'r') or (t.typtype = 'b' and t.typcategory <> 'A')
       or (t.typtype = 'c' and c.relkind = 'c')) and t.typisdefined and {filter}"
    )
}

pub(super) fn default_privileges(scope: &Scope) -> String {
    // Within one schema the list starts out empty.
    let privileges = privileges("a.defaclacl", "c", "a.defaclrole");
    let filter = &scope.schemas;
    format!(
        "\
select n.nspname, pg_get_userbyid(a.defaclrole),
       case a.defaclobjtype when 'r' then 'TABLES' when 'S' then 'SEQUENCES'
            when 'f' then 'FUNCTIONS' when 'T' then 'TYPES' else 'LARGE OBJECTS' end,
       {privileges}
from pg_catalog.pg_default_acl a
join pg_catalog.pg_namespace n on n.oid = a.defaclnamespace
where {filter}"
    )
}

/// What relations, routines, and types need to exist, as far as it isn't part
/// of the database itself. Sources are `r`, `f`, or `t` and a number, targets
/// the same with their names.
/// Everything that depends on the objects within the scope, by class and
/// number, with the objects themselves and the parents of tables.
///
/// What only has a foreign key, a check, or the like that depends on them is a
/// leaf (`l`): what depends on that in turn isn't affected.
pub(super) fn dependents(scope: &Scope) -> String {
    let (relations, routines, types) = (&scope.relations, &scope.routines, &scope.types);
    let sequences = &scope.sequences;
    format!(
        "\
with recursive seeds (class, id) as (
  select 'r', c.oid from pg_catalog.pg_class c
  join pg_catalog.pg_namespace n on n.oid = c.relnamespace where {RELATION_KINDS} and {relations}
  union all
  select 'r', c.oid from pg_catalog.pg_class c
  join pg_catalog.pg_namespace n on n.oid = c.relnamespace
  left join pg_catalog.pg_class t on false
  where c.relkind = 'S' and {sequences}
  union all
  select 'f', p.oid from pg_catalog.pg_proc p
  join pg_catalog.pg_namespace n on n.oid = p.pronamespace where {routines}
  union all
  select 't', t.oid from pg_catalog.pg_type t
  join pg_catalog.pg_namespace n on n.oid = t.typnamespace where {types}
), found (class, id, leaf) as (
  select class, id, false from seeds
  union
  select next.class, next.id, next.leaf
  from found f cross join lateral (
    -- Tables get what their parents have.
    select 'r', i.inhrelid, false
    from pg_catalog.pg_inherits i join pg_catalog.pg_class k on k.oid = i.inhrelid
    where f.class = 'r' and i.inhparent = f.id and k.relkind in ('r', 'p', 'f')
    union all
    -- A table has a type of the same name, and each type one for arrays. Only
    -- this way around there is an index.
    select 't', k.reltype, false from pg_catalog.pg_class k
    where f.class = 'r' and k.oid = f.id and k.reltype <> 0
    union all
    select 't', y.typarray, false from pg_catalog.pg_type y
    where f.class = 't' and y.oid = f.id and y.typarray <> 0
    union all
    select 't', g.rngmultitypid, false from pg_catalog.pg_range g
    where f.class = 't' and g.rngtypid = f.id
    union all
    select x.class, x.id, x.leaf
    from pg_catalog.pg_depend d
    cross join lateral (
      select 'r', w.ev_class, w.rulename <> '_RETURN' from pg_catalog.pg_rewrite w
      where d.classid = 'pg_catalog.pg_rewrite'::regclass and w.oid = d.objid
      union all
      select case c.relkind when 'c' then 't' else 'r' end,
             case c.relkind when 'c' then c.reltype else c.oid end, false
      from pg_catalog.pg_class c
      where d.classid = 'pg_catalog.pg_class'::regclass and c.oid = d.objid
        and c.relkind in ('r', 'p', 'v', 'm', 'f', 'c')
      union all
      select 'r', i.indrelid, true from pg_catalog.pg_index i
      where d.classid = 'pg_catalog.pg_class'::regclass and i.indexrelid = d.objid
      union all
      select 'f', p.oid, false from pg_catalog.pg_proc p
      where d.classid = 'pg_catalog.pg_proc'::regclass and p.oid = d.objid
      union all
      select 't', y.oid, false from pg_catalog.pg_type y
      where d.classid = 'pg_catalog.pg_type'::regclass and y.oid = d.objid
      union all
      select case when o.contypid <> 0 then 't' else 'r' end,
             case when o.contypid <> 0 then o.contypid else o.conrelid end, true
      from pg_catalog.pg_constraint o
      where d.classid = 'pg_catalog.pg_constraint'::regclass and o.oid = d.objid
      union all
      select 'r', a.adrelid, false from pg_catalog.pg_attrdef a
      where d.classid = 'pg_catalog.pg_attrdef'::regclass and a.oid = d.objid
      union all
      select 'r', g.tgrelid, true from pg_catalog.pg_trigger g
      where d.classid = 'pg_catalog.pg_trigger'::regclass and g.oid = d.objid
      union all
      select 'r', p.polrelid, true from pg_catalog.pg_policy p
      where d.classid = 'pg_catalog.pg_policy'::regclass and p.oid = d.objid
      union all
      select 'r', e.stxrelid, true from pg_catalog.pg_statistic_ext e
      where d.classid = 'pg_catalog.pg_statistic_ext'::regclass and e.oid = d.objid
    ) x (class, id, leaf)
    where d.refobjid = f.id and d.refclassid = case f.class
            when 'r' then 'pg_catalog.pg_class'::regclass
            when 'f' then 'pg_catalog.pg_proc'::regclass
            else 'pg_catalog.pg_type'::regclass end
      and d.deptype in ('n', 'a', 'i')
  ) next (class, id, leaf)
  where not f.leaf and next.id >= 16384
)
select distinct class, id from found
union
select 'r', i.inhparent from pg_catalog.pg_inherits i join seeds s on s.id = i.inhrelid"
    )
}

pub(super) fn dependencies(scope: &Scope) -> String {
    let multirange = match scope.major {
        ..14 => "",
        _ => "left join pg_catalog.pg_range mr on mr.rngmultitypid = t.oid",
    };
    let range = match scope.major {
        ..14 => "null::oid",
        _ => "mr.rngtypid",
    };
    let (relations, routines, types) = (&scope.relations, &scope.routines, &scope.types);
    format!(
        "\
with sources (class, id, classid, objid) as (
  select 'r', c.oid, 'pg_catalog.pg_class'::regclass, c.oid
  from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace
  where {RELATION_KINDS} and {relations}
  union all
  select 'r', c.oid, 'pg_catalog.pg_rewrite'::regclass, w.oid
  from pg_catalog.pg_rewrite w join pg_catalog.pg_class c on c.oid = w.ev_class
  join pg_catalog.pg_namespace n on n.oid = c.relnamespace
  where w.rulename = '_RETURN' and {relations}
  union all
  select 'r', c.oid, 'pg_catalog.pg_attrdef'::regclass, a.oid
  from pg_catalog.pg_attrdef a join pg_catalog.pg_class c on c.oid = a.adrelid
  join pg_catalog.pg_namespace n on n.oid = c.relnamespace where {relations}
  union all
  select 'r', c.oid, 'pg_catalog.pg_constraint'::regclass, o.oid
  from pg_catalog.pg_constraint o join pg_catalog.pg_class c on c.oid = o.conrelid
  join pg_catalog.pg_namespace n on n.oid = c.relnamespace
  where o.contype in ('c', 'x') and {relations}
  union all
  select 'f', p.oid, 'pg_catalog.pg_proc'::regclass, p.oid
  from pg_catalog.pg_proc p join pg_catalog.pg_namespace n on n.oid = p.pronamespace
  where {routines}
  union all
  select 't', t.oid, x.classid, x.objid
  from pg_catalog.pg_type t join pg_catalog.pg_namespace n on n.oid = t.typnamespace
  cross join lateral (
    select 'pg_catalog.pg_type'::regclass, t.oid
    union all
    select 'pg_catalog.pg_class'::regclass, t.typrelid where t.typtype = 'c'
    union all
    select 'pg_catalog.pg_constraint'::regclass, o.oid
    from pg_catalog.pg_constraint o where t.typtype = 'd' and o.contypid = t.oid) x (classid, objid)
  where t.oid >= 16384 and {types}
), needs as (
  select distinct s.class, s.id, d.refclassid, d.refobjid
  from sources s
  join pg_catalog.pg_depend d on d.classid = s.classid and d.objid = s.objid
  where d.deptype = 'n' and d.refobjid >= 16384
), types as (
  select t.oid, coalesce(e.oid, {range}, t.oid) as real
  from pg_catalog.pg_type t
  left join pg_catalog.pg_type e on e.oid = t.typelem and t.typlen = -1 and t.typcategory = 'A'
  {multirange}
  where t.oid >= 16384
)
select s.class, s.id, 'r', c.relkind, n.nspname, c.relname, null
from needs s
join pg_catalog.pg_class c on s.refclassid = 'pg_catalog.pg_class'::regclass and c.oid = s.refobjid
join pg_catalog.pg_namespace n on n.oid = c.relnamespace
where c.relkind in ('r', 'p', 'v', 'm', 'f', 'S')
union all
select s.class, s.id, 'f', p.prokind, n.nspname, p.proname, oidvectortypes(p.proargtypes)
from needs s
join pg_catalog.pg_proc p on s.refclassid = 'pg_catalog.pg_proc'::regclass and p.oid = s.refobjid
join pg_catalog.pg_namespace n on n.oid = p.pronamespace
union all
select distinct s.class, s.id, case when c.relkind <> 'c' then 'r' else 't' end,
       case when c.relkind <> 'c' then c.relkind else r.typtype end, n.nspname, r.typname, null
from needs s
join types t on s.refclassid = 'pg_catalog.pg_type'::regclass and t.oid = s.refobjid
join pg_catalog.pg_type r on r.oid = t.real
join pg_catalog.pg_namespace n on n.oid = r.typnamespace
left join pg_catalog.pg_class c on c.oid = r.typrelid"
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
pub(super) fn references(table: u32, scope: &Scope) -> String {
    let own = constraints(&Scope {
        relations: format!("o.confrelid = {table} and o.contype = 'f' and o.conparentid = 0"),
        ..scope.clone()
    });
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
