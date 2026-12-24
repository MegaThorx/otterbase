use super::{super::ddl::PostgresDdl, identifier, literal, qualified};
use crate::{
    QueryError, Session,
    admin::{
        Grant, GrantAction, GrantChange, GrantKind, GrantObject, Grantee, Grants, Membership,
        PasswordChange, PasswordState, RoleDetails, Roles, Tie,
    },
    catalog::{ObjectKind, ObjectName, ObjectRef},
    ddl::DdlWriter as _,
};

/// Objects read at most, for those who may use everything.
const MOST: usize = 5_000;

fn roles_query(major: u32) -> String {
    // Before 16, a membership had no settings of its own.
    let options = match major {
        ..16 => "null, null",
        _ => "bool_or(m.inherit_option), bool_or(m.set_option)",
    };
    format!(
        "select r.rolname, r.rolcanlogin, r.rolsuper, r.rolcreatedb, r.rolcreaterole,
    r.rolinherit, r.rolreplication, r.rolbypassrls, r.rolconnlimit,
    nullif(r.rolvaliduntil, 'infinity')::timestamptz(0), shobj_description(r.oid, 'pg_authid'),
    (select json_agg(g order by g->>0) from (
        select json_build_array(p.rolname, bool_or(m.admin_option), {options},
            json_agg(o.rolname order by o.rolname) filter (where o.rolname is not null)) as g
        from pg_auth_members m join pg_roles p on p.oid = m.roleid
        left join pg_roles o on o.oid = m.grantor
        where m.member = r.oid group by p.rolname
    ) g), r.rolname ~ '^pg_', r.rolname = current_user
from pg_roles r order by r.rolname"
    )
}

const PASSWORDS: &str = "
select rolname, case when rolpassword is null then 'none'
    when rolpassword like 'md5%' then 'md5' else 'set' end
from pg_authid";

/// The group, then whether the member is an administrator, inherits, and may
/// become it, and who granted it.
type MembershipRow = (
    String,
    bool,
    Option<bool>,
    Option<bool>,
    Option<Vec<String>>,
);

pub async fn read(session: &Session) -> Result<Roles, QueryError> {
    let major = session.server().major;
    let rows = session.fetch(&roles_query(major)).await?;
    let mut roles = Roles::default();
    for row in rows.iter() {
        let memberships: Vec<MembershipRow> = row
            .get(11)
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        let member_of = memberships
            .into_iter()
            .map(|(role, admin, inherit, set, grantors)| Membership {
                role,
                admin,
                inherit,
                set,
                grantors: match major {
                    ..16 => Vec::new(),
                    _ => grantors.unwrap_or_default(),
                },
            });
        let role = RoleDetails {
            name: row.text(0).to_owned(),
            can_login: row.bool(1),
            superuser: row.bool(2),
            create_databases: row.bool(3),
            create_roles: row.bool(4),
            inherits: row.bool(5),
            replication: row.bool(6),
            bypasses_policies: row.bool(7),
            // -1 stands for no limit.
            connection_limit: row.parse(8),
            valid_until: row.string(9),
            comment: row.string(10),
            member_of: member_of.collect(),
            is_system: row.bool(12),
            ..RoleDetails::default()
        };
        if row.bool(13) {
            roles.current = role.name.clone();
            roles.is_superuser = role.superuser;
            roles.can_create = role.superuser || role.create_roles;
        }
        roles.roles.push(role);
    }
    if roles.is_superuser {
        let rows = session.fetch(PASSWORDS).await?;
        for row in rows.iter() {
            let role = roles.roles.iter_mut().find(|role| role.name == row.text(0));
            if let Some(role) = role {
                role.password = match row.text(1) {
                    "none" => PasswordState::None,
                    "md5" => PasswordState::Weak,
                    _ => PasswordState::Set,
                };
            }
        }
    }
    Ok(roles)
}

/// Every kind of object with its owner, its privileges, and the letter that
/// stands for its kind among the defaults. Those of the server's own schemas
/// are left out.
const OBJECTS: &str = "
objects (kind, schema, name, detail, owner, acl, letter, is_noise) as (
    select 'database', '', datname::text, null, datdba, datacl, 'd'::\"char\", false
    from pg_database where not datistemplate
    union all
    select 'schema', '', nspname, null, nspowner, nspacl, 'n', nspname ~ '^pg_|^information_schema$'
    from pg_namespace
    union all
    select case c.relkind when 'S' then 'sequence' else 'table' end, n.nspname, c.relname, null,
        c.relowner, c.relacl, case c.relkind when 'S' then 's'::\"char\" else 'r' end,
        n.nspname ~ '^pg_|^information_schema$'
    from pg_class c join pg_namespace n on n.oid = c.relnamespace
    where c.relkind in ('r', 'p', 'v', 'm', 'f', 'S')
    union all
    select 'column', n.nspname, c.relname, a.attname, c.relowner, a.attacl, 'c',
        n.nspname ~ '^pg_|^information_schema$'
    from pg_attribute a join pg_class c on c.oid = a.attrelid
    join pg_namespace n on n.oid = c.relnamespace
    where a.attacl is not null and a.attnum > 0 and not a.attisdropped
    union all
    select 'routine', n.nspname, p.proname, oidvectortypes(p.proargtypes),
        p.proowner, p.proacl, 'f', n.nspname ~ '^pg_|^information_schema$'
        or (p.proacl is null and exists (select from pg_depend d
            where d.classid = 'pg_proc'::regclass and d.objid = p.oid and d.deptype = 'e'))
    from pg_proc p join pg_namespace n on n.oid = p.pronamespace
    union all
    -- Everyone may use a type unless somebody said otherwise.
    select 'type', n.nspname, t.typname, null, t.typowner, t.typacl, 'T',
        n.nspname ~ '^pg_|^information_schema$' or t.typacl is null
    from pg_type t join pg_namespace n on n.oid = t.typnamespace
    where t.typtype in ('b', 'c', 'd', 'e', 'm', 'r') and t.typcategory <> 'A'
    union all
    select 'language', '', lanname, null, lanowner, lanacl, 'l', lanacl is null from pg_language
    union all
    select 'wrapper', '', fdwname, null, fdwowner, fdwacl, 'F', false from pg_foreign_data_wrapper
    union all
    select 'server', '', srvname, null, srvowner, srvacl, 'S', false from pg_foreign_server
    union all
    select 'tablespace', '', spcname, null, spcowner, spcacl, 't', spcname ~ '^pg_'
    from pg_tablespace
)";

const KINDS: [(&str, GrantKind); 16] = [
    ("database", GrantKind::Database),
    ("schema", GrantKind::Schema),
    ("table", GrantKind::Table),
    ("column", GrantKind::Column),
    ("sequence", GrantKind::Sequence),
    ("routine", GrantKind::Routine),
    ("type", GrantKind::Type),
    ("language", GrantKind::Language),
    ("wrapper", GrantKind::ForeignWrapper),
    ("server", GrantKind::ForeignServer),
    ("tablespace", GrantKind::Tablespace),
    ("future r", GrantKind::FutureTables),
    ("future S", GrantKind::FutureSequences),
    ("future f", GrantKind::FutureRoutines),
    ("future T", GrantKind::FutureTypes),
    ("future n", GrantKind::FutureSchemas),
];

fn kind_named(name: &str) -> Option<GrantKind> {
    let known = KINDS.iter().find(|(other, _)| *other == name)?;
    Some(known.1)
}

pub async fn grants(session: &Session, grantee: &Grantee) -> Result<Grants, QueryError> {
    let role = match grantee {
        Grantee::Everyone => "select 0::oid as oid".to_owned(),
        Grantee::Role(name) => {
            format!("select oid from pg_roles where rolname = {}", literal(name))
        }
    };
    let sql = format!(
        "with {OBJECTS}, grantee as ({role}),
found as (
    select o.kind, o.schema, o.name, o.detail, o.owner = g.oid as is_owner,
        json_agg(json_build_array(x.privilege_type, x.is_grantable) order by x.privilege_type)
            as privileges
    from grantee g cross join objects o
    cross join lateral aclexplode(coalesce(o.acl, acldefault(o.letter, o.owner))) x
    where x.grantee = g.oid and not o.is_noise
    group by 1, 2, 3, 4, 5
    union all
    select 'future ' || d.defaclobjtype::text, coalesce(n.nspname, ''), o.rolname, null, false,
        json_agg(json_build_array(x.privilege_type, x.is_grantable) order by x.privilege_type)
    from grantee g cross join pg_default_acl d
    join pg_roles o on o.oid = d.defaclrole
    left join pg_namespace n on n.oid = d.defaclnamespace
    cross join lateral aclexplode(d.defaclacl) x
    where x.grantee = g.oid and d.defaclobjtype in ('r', 'S', 'f', 'T', 'n')
    group by 1, 2, 3
)
select * from found order by is_owner, kind, schema, name, detail limit {}",
        MOST + 1
    );
    let rows = session.fetch(&sql).await?;
    let grants = rows.iter().take(MOST).filter_map(|row| {
        let privileges: Vec<(String, Option<bool>)> = serde_json::from_str(row.get(5)?).ok()?;
        let mut all: Vec<(String, bool)> = Vec::new();
        // Several roles can have granted the same.
        for (name, grantable) in privileges {
            let grantable = grantable.unwrap_or_default();
            match all.iter_mut().find(|(other, _)| *other == name) {
                Some(known) => known.1 |= grantable,
                None => all.push((name, grantable)),
            }
        }
        Some(Grant {
            object: GrantObject {
                kind: kind_named(row.text(0))?,
                name: ObjectName::new(row.text(1), row.text(2)),
                detail: row.string(3),
            },
            privileges: all,
            is_owner: row.bool(4),
        })
    });
    let mut grants: Vec<_> = grants.collect();
    grants.sort_by(|a, b| (a.is_owner, &a.object).cmp(&(b.is_owner, &b.object)));
    Ok(Grants {
        grants,
        is_cut: rows.len() > MOST,
        ..Grants::default()
    })
}

pub async fn grantable(session: &Session, kind: GrantKind) -> Result<Vec<GrantObject>, QueryError> {
    let sql = match kind {
        // Those without privileges of their own aren't among the objects.
        GrantKind::Column => "
            select 'column', n.nspname, c.relname, a.attname from pg_attribute a
            join pg_class c on c.oid = a.attrelid join pg_namespace n on n.oid = c.relnamespace
            where c.relkind in ('r', 'p', 'v', 'm', 'f') and a.attnum > 0 and not a.attisdropped
                and n.nspname !~ '^pg_|^information_schema$'
            order by 2, 3, a.attnum limit 20000"
            .to_owned(),
        GrantKind::Type => "
            select 'type', n.nspname, t.typname, null from pg_type t
            join pg_namespace n on n.oid = t.typnamespace
            left join pg_class c on c.oid = t.typrelid
            where t.typcategory <> 'A' and (c.oid is null or c.relkind = 'c')
                and n.nspname !~ '^pg_|^information_schema$'
            order by 2, 3 limit 20000"
            .to_owned(),
        // One for each owner, who are the roles, and each schema.
        kind if kind.is_future() => {
            let schemas = match kind {
                GrantKind::FutureSchemas => "",
                _ => {
                    "union all select nspname from pg_namespace \
                     where nspname !~ '^pg_|^information_schema$'"
                }
            };
            let name = KINDS.iter().find(|(_, other)| *other == kind);
            format!(
                "select {}, s.name, r.rolname, null
                from (select '' as name {schemas}) s cross join pg_roles r
                where r.rolname !~ '^pg_' and pg_has_role(r.oid, 'member')
                order by r.rolname <> current_user, r.rolname, s.name limit 20000",
                literal(name.map_or("", |(name, _)| name))
            )
        }
        kind => {
            let name = KINDS.iter().find(|(_, other)| *other == kind);
            format!(
                "with {OBJECTS} select kind, schema, name, detail from objects
                where kind = {} and (not is_noise or kind = 'language')
                order by schema, name, detail limit 20000",
                literal(name.map_or("", |(name, _)| name))
            )
        }
    };
    let rows = session.fetch(&sql).await?;
    let objects = rows.iter().map(|row| GrantObject {
        kind,
        name: ObjectName::new(row.text(1), row.text(2)),
        detail: row.string(3),
    });
    Ok(objects.collect())
}

pub fn privileges(major: u32, kind: GrantKind) -> &'static [&'static str] {
    match kind {
        GrantKind::Database => &["CONNECT", "CREATE", "TEMPORARY"],
        GrantKind::Schema | GrantKind::FutureSchemas => &["USAGE", "CREATE"],
        GrantKind::Table | GrantKind::FutureTables => {
            const ALL: [&str; 8] = [
                "SELECT",
                "INSERT",
                "UPDATE",
                "DELETE",
                "TRUNCATE",
                "REFERENCES",
                "TRIGGER",
                "MAINTAIN",
            ];
            match major {
                ..17 => ALL.split_at(7).0,
                _ => &ALL,
            }
        }
        GrantKind::Column => &["SELECT", "INSERT", "UPDATE", "REFERENCES"],
        GrantKind::Sequence | GrantKind::FutureSequences => &["USAGE", "SELECT", "UPDATE"],
        GrantKind::Routine | GrantKind::FutureRoutines => &["EXECUTE"],
        GrantKind::Tablespace => &["CREATE"],
        GrantKind::Type
        | GrantKind::FutureTypes
        | GrantKind::Language
        | GrantKind::ForeignWrapper
        | GrantKind::ForeignServer => &["USAGE"],
        GrantKind::Everywhere | GrantKind::ServerItself | GrantKind::Procedure => &[],
    }
}

pub fn change_grants(grantee: &Grantee, changes: &[GrantChange]) -> Vec<String> {
    let grantee = match grantee {
        Grantee::Everyone => "public".to_owned(),
        Grantee::Role(name) => identifier(name),
    };
    let mut groups: Vec<(&GrantObject, GrantAction, Vec<&str>)> = Vec::new();
    for change in changes {
        let is_same = |(object, action, _): &&mut (&GrantObject, GrantAction, Vec<&str>)| {
            **object == change.object && *action == change.action
        };
        match groups.iter_mut().find(is_same) {
            Some((_, _, privileges)) => privileges.push(&change.privilege),
            None => groups.push((&change.object, change.action, vec![&change.privilege])),
        }
    }
    // Taking away comes first, so that nothing just granted gets lost.
    groups.sort_by_key(|(_, action, _)| *action);
    groups
        .into_iter()
        .map(|(object, action, privileges)| {
            let privileges = match (&object.detail, object.kind) {
                (Some(column), GrantKind::Column) => {
                    let column = identifier(column);
                    let each = privileges.iter().map(|name| format!("{name} ({column})"));
                    each.collect::<Vec<_>>().join(", ")
                }
                _ => privileges.join(", "),
            }
            .to_lowercase_keywords();
            let (start, on) = target(object);
            let (verb, option, link, end) = match action {
                GrantAction::Grant => ("grant", "", "to", ""),
                GrantAction::GrantWithOption => ("grant", "", "to", " with grant option"),
                GrantAction::Revoke => ("revoke", "", "from", ""),
                GrantAction::RevokeOption => ("revoke", "grant option for ", "from", ""),
            };
            format!("{start}{verb} {option}{privileges} on {on} {link} {grantee}{end}")
        })
        .collect()
}

trait Keywords {
    fn to_lowercase_keywords(self) -> String;
}

impl Keywords for String {
    /// Privileges come in upper case. Names of columns, in quotes, stay.
    fn to_lowercase_keywords(self) -> String {
        let mut is_quoted = false;
        self.chars()
            .map(|c| {
                is_quoted ^= c == '"';
                if is_quoted { c } else { c.to_ascii_lowercase() }
            })
            .collect()
    }
}

/// What comes before `GRANT`, and what follows `ON`.
fn target(object: &GrantObject) -> (String, String) {
    let ObjectName { schema, name } = &object.name;
    if object.kind.is_future() {
        let place = match schema.as_str() {
            "" => String::new(),
            schema => format!(" in schema {}", identifier(schema)),
        };
        let what = match object.kind {
            GrantKind::FutureSequences => "sequences",
            GrantKind::FutureRoutines => "routines",
            GrantKind::FutureTypes => "types",
            GrantKind::FutureSchemas => "schemas",
            _ => "tables",
        };
        let start = format!(
            "alter default privileges for role {}{place} ",
            identifier(name)
        );
        return (start, what.to_owned());
    }
    let full = qualified(schema, name);
    let on = match object.kind {
        GrantKind::Database => format!("database {full}"),
        GrantKind::Schema => format!("schema {full}"),
        GrantKind::Sequence => format!("sequence {full}"),
        // The server wrote the arguments, with quotes where they are needed.
        GrantKind::Routine => {
            format!(
                "routine {full}({})",
                object.detail.as_deref().unwrap_or_default()
            )
        }
        GrantKind::Type => format!("type {full}"),
        GrantKind::Language => format!("language {full}"),
        GrantKind::ForeignWrapper => format!("foreign data wrapper {full}"),
        GrantKind::ForeignServer => format!("foreign server {full}"),
        GrantKind::Tablespace => format!("tablespace {full}"),
        _ => format!("table {full}"),
    };
    (String::new(), on)
}

/// Hashed here, so that neither the network nor the logs of the server ever
/// see it. The server accepts this whatever it uses for hashing itself.
fn password_option(change: &PasswordChange) -> Option<String> {
    match change {
        PasswordChange::Keep => None,
        PasswordChange::Remove => Some("password null".to_owned()),
        PasswordChange::Set(password) => {
            let hash = postgres_protocol::password::scram_sha_256(password.reveal().as_bytes());
            Some(format!("password {}", literal(&hash)))
        }
    }
}

type Attribute = (fn(&RoleDetails) -> bool, &'static str, &'static str);

const ATTRIBUTES: [Attribute; 7] = [
    (|role| role.can_login, "login", "nologin"),
    (|role| role.superuser, "superuser", "nosuperuser"),
    (|role| role.create_databases, "createdb", "nocreatedb"),
    (|role| role.create_roles, "createrole", "nocreaterole"),
    (|role| role.inherits, "inherit", "noinherit"),
    (|role| role.replication, "replication", "noreplication"),
    (|role| role.bypasses_policies, "bypassrls", "nobypassrls"),
];

pub fn change(
    major: u32,
    before: Option<&RoleDetails>,
    after: &RoleDetails,
    password: &PasswordChange,
) -> Vec<String> {
    let name = identifier(&after.name);
    let mut statements = Vec::new();
    // What a new role has unless one says otherwise.
    let fresh = RoleDetails {
        can_login: false,
        ..RoleDetails::default()
    };
    if let Some(before) = before
        && before.name != after.name
    {
        statements.push(format!(
            "alter role {} rename to {name}",
            identifier(&before.name)
        ));
    }
    let old = before.unwrap_or(&fresh);
    let mut options: Vec<String> = ATTRIBUTES
        .iter()
        .filter(|(value, _, _)| value(old) != value(after))
        .map(|(value, yes, no)| (if value(after) { *yes } else { *no }).to_owned())
        .collect();
    if old.connection_limit != after.connection_limit {
        let limit = after.connection_limit.map_or(-1, i64::from);
        options.push(format!("connection limit {limit}"));
    }
    if old.valid_until != after.valid_until {
        let until = after.valid_until.as_deref().unwrap_or("infinity");
        options.push(format!("valid until {}", literal(until)));
    }
    options.extend(password_option(password));
    let options = options.join(" ");
    match before {
        None if options.is_empty() => statements.push(format!("create role {name}")),
        None => statements.push(format!("create role {name} {options}")),
        Some(_) if options.is_empty() => {}
        Some(_) => statements.push(format!("alter role {name} {options}")),
    }
    if old.comment != after.comment {
        let comment = match after.comment.as_deref() {
            None | Some("") => "null".to_owned(),
            Some(comment) => literal(comment),
        };
        statements.push(format!("comment on role {name} is {comment}"));
    }
    memberships(major, old, after, &mut statements);
    statements
}

fn memberships(major: u32, old: &RoleDetails, new: &RoleDetails, out: &mut Vec<String>) {
    let member = identifier(&new.name);
    for gone in &old.member_of {
        if new.member_of.iter().any(|other| other.role == gone.role) {
            continue;
        }
        let group = identifier(&gone.role);
        match gone.grantors.is_empty() {
            true => out.push(format!("revoke {group} from {member}")),
            // Without the right name, the server only warns and does nothing.
            false => out.extend(gone.grantors.iter().map(|grantor| {
                format!(
                    "revoke {group} from {member} granted by {}",
                    identifier(grantor)
                )
            })),
        }
    }
    for wanted in &new.member_of {
        let known = old.member_of.iter().find(|other| other.role == wanted.role);
        let group = identifier(&wanted.role);
        let is_same = known.is_some_and(|known| {
            (known.admin, known.inherit, known.set) == (wanted.admin, wanted.inherit, wanted.set)
        });
        if is_same {
            continue;
        }
        if major < 16 {
            out.push(match (known, wanted.admin) {
                (Some(_), false) => format!("revoke admin option for {group} from {member}"),
                (_, true) => format!("grant {group} to {member} with admin option"),
                (None, false) => format!("grant {group} to {member}"),
            });
            continue;
        }
        let mut options = Vec::new();
        let was = known.map(|known| (Some(known.admin), known.inherit, known.set));
        let (admin, inherit, set) = was.unwrap_or((Some(false), None, None));
        for (name, before, value) in [
            ("admin", admin, Some(wanted.admin)),
            ("inherit", inherit, wanted.inherit),
            ("set", set, wanted.set),
        ] {
            if let Some(value) = value
                && before != Some(value)
            {
                options.push(format!("{name} {value}"));
            }
        }
        let with = match options.is_empty() {
            true => String::new(),
            false => format!(" with {}", options.join(", ")),
        };
        let by = known.and_then(|known| known.grantors.first());
        let by = by.map(|by| format!(" granted by {}", identifier(by)));
        out.push(format!(
            "grant {group} to {member}{with}{}",
            by.unwrap_or_default()
        ));
    }
}

/// With an heir, nothing that the role owns here gets lost: `DROP OWNED` then
/// only takes its privileges away.
pub fn drop_role(name: &str, heir: Option<&str>) -> Vec<String> {
    let role = ObjectRef::server(ObjectKind::Role, name);
    let name = identifier(name);
    let mut statements = Vec::new();
    if let Some(heir) = heir {
        statements.push(format!("REASSIGN OWNED BY {name} TO {}", identifier(heir)));
        statements.push(format!("DROP OWNED BY {name}"));
    }
    statements.push(PostgresDdl.drop(&role));
    statements
}

pub async fn ties(session: &Session, name: &str) -> Result<Vec<Tie>, QueryError> {
    let sql = format!(
        "select d.datname, count(*) filter (where s.deptype = 'o'),
    count(*) filter (where s.deptype <> 'o'), d.datname = current_database()
from pg_shdepend s left join pg_database d on d.oid = s.dbid
where s.refclassid = 'pg_authid'::regclass
    and s.refobjid = (select oid from pg_roles where rolname = {})
    -- Its memberships go with it.
    and s.classid <> 'pg_auth_members'::regclass
group by d.datname order by d.datname nulls first",
        literal(name)
    );
    let rows = session.fetch(&sql).await?;
    let ties = rows.iter().map(|row| Tie {
        database: row.string(0),
        owns: row.parse(1).unwrap_or_default(),
        granted: row.parse(2).unwrap_or_default(),
        is_here: row.bool(3),
    });
    Ok(ties.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Password, dialect::redact, postgres::RULES};

    fn role(name: &str) -> RoleDetails {
        RoleDetails {
            name: name.into(),
            ..RoleDetails::default()
        }
    }

    fn member(role: &str, admin: bool) -> Membership {
        Membership {
            role: role.into(),
            admin,
            ..Membership::default()
        }
    }

    fn changes(major: u32, before: Option<&RoleDetails>, after: &RoleDetails) -> Vec<String> {
        change(major, before, after, &PasswordChange::Keep)
    }

    #[test]
    fn only_says_what_is_different() {
        let new = RoleDetails {
            create_databases: true,
            connection_limit: Some(3),
            valid_until: Some("2030-01-01".into()),
            comment: Some("it's".into()),
            ..role("a\"b")
        };
        assert_eq!(
            changes(18, None, &new),
            [
                "create role \"a\"\"b\" login createdb connection limit 3 valid until '2030-01-01'",
                "comment on role \"a\"\"b\" is 'it''s'",
            ]
        );
        assert!(changes(18, Some(&new), &new).is_empty());
        let plain = RoleDetails {
            can_login: false,
            ..role("b")
        };
        assert_eq!(changes(18, None, &plain), ["create role \"b\""]);
        assert_eq!(
            changes(18, Some(&new), &plain),
            [
                "alter role \"a\"\"b\" rename to \"b\"",
                "alter role \"b\" nologin nocreatedb connection limit -1 valid until 'infinity'",
                "comment on role \"b\" is null",
            ]
        );
    }

    #[test]
    fn memberships_by_version() {
        let mut before = role("m");
        before.member_of = vec![member("gone", false), member("kept", true)];
        let mut after = role("m");
        after.member_of = vec![member("kept", false), member("new", true)];
        assert_eq!(
            changes(15, Some(&before), &after),
            [
                "revoke \"gone\" from \"m\"",
                "revoke admin option for \"kept\" from \"m\"",
                "grant \"new\" to \"m\" with admin option",
            ]
        );
        for membership in &mut before.member_of {
            membership.grantors = vec!["g".into()];
            membership.inherit = Some(true);
        }
        after.member_of[0].inherit = Some(false);
        after.member_of[1].set = Some(false);
        assert_eq!(
            changes(16, Some(&before), &after),
            [
                "revoke \"gone\" from \"m\" granted by \"g\"",
                "grant \"kept\" to \"m\" with admin false, inherit false granted by \"g\"",
                "grant \"new\" to \"m\" with admin true, set false",
            ]
        );
    }

    #[test]
    fn passwords_are_hashed_and_hidden() {
        let password = PasswordChange::Set(Password::new("s3cret word"));
        let sql = change(18, None, &role("a"), &password).join(";\n");
        assert!(!sql.contains("s3cret"), "{sql}");
        assert!(sql.contains("password 'SCRAM-SHA-256$4096:"), "{sql}");
        let shown = redact(&sql, &RULES);
        assert!(shown.ends_with("password '***'"), "{shown}");
        assert!(!format!("{password:?}").contains("s3cret"));
        let none = change(18, Some(&role("a")), &role("a"), &PasswordChange::Remove);
        assert_eq!(none, ["alter role \"a\" password null"]);
    }

    #[test]
    fn grants_one_statement_for_each_object() {
        let object = |kind, schema: &str, name: &str, detail: Option<&str>| GrantObject {
            kind,
            name: ObjectName::new(schema, name),
            detail: detail.map(str::to_owned),
        };
        let table = object(GrantKind::Table, "s", "T", None);
        let change = |object: &GrantObject, privilege: &str, action| GrantChange {
            object: object.clone(),
            privilege: privilege.into(),
            action,
        };
        let column = object(GrantKind::Column, "s", "T", Some("A b"));
        let future = object(GrantKind::FutureTables, "s", "owner", None);
        let routine = object(GrantKind::Routine, "s", "f", Some("a integer"));
        let sql = change_grants(
            &Grantee::Role("r".into()),
            &[
                change(&table, "SELECT", GrantAction::Grant),
                change(&table, "INSERT", GrantAction::Grant),
                change(&table, "DELETE", GrantAction::Revoke),
                change(&column, "UPDATE", GrantAction::GrantWithOption),
                change(&future, "SELECT", GrantAction::Grant),
                change(&routine, "EXECUTE", GrantAction::RevokeOption),
            ],
        );
        assert_eq!(
            sql,
            [
                "revoke delete on table \"s\".\"T\" from \"r\"",
                "revoke grant option for execute on routine \"s\".\"f\"(a integer) from \"r\"",
                "grant select, insert on table \"s\".\"T\" to \"r\"",
                "alter default privileges for role \"owner\" in schema \"s\" grant select on tables to \"r\"",
                "grant update (\"A b\") on table \"s\".\"T\" to \"r\" with grant option",
            ]
        );
        let everyone = change_grants(
            &Grantee::Everyone,
            &[change(
                &object(GrantKind::Schema, "", "s", None),
                "USAGE",
                GrantAction::Revoke,
            )],
        );
        assert_eq!(everyone, ["revoke usage on schema \"s\" from public"]);
    }

    #[test]
    fn an_heir_gets_everything_first() {
        assert_eq!(drop_role("a", None), ["DROP ROLE a"]);
        assert_eq!(
            drop_role("a", Some("b")),
            [
                "REASSIGN OWNED BY \"a\" TO \"b\"",
                "DROP OWNED BY \"a\"",
                "DROP ROLE a"
            ]
        );
    }
}
