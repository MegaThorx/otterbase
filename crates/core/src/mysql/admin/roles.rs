//! Accounts, roles, and what they may do. Both servers tell the latter best in
//! `SHOW GRANTS`: their tables leave out some of it.

use aws_lc_rs::{
    digest,
    rand::{SecureRandom as _, SystemRandom},
};

use super::{
    super::{
        ddl::account,
        dialect::{RULES, unquoted},
        introspect::Version,
    },
    if_allowed, is_maria, literal, qualified,
};
use crate::{
    Password, QueryError, ServerInfo, Session,
    admin::{
        Grant, GrantAction, GrantChange, GrantKind, GrantObject, Grantee, Grants, Membership,
        PasswordChange, PasswordState, RoleDetails, Roles, Tie,
    },
    catalog::ObjectName,
    dialect::{TokenKind, tokens},
};

/// Objects that can be picked at most.
const MOST: usize = 20_000;

/// What stands for everyone in MariaDB.
const PUBLIC: &str = "PUBLIC";
/// The right to pass the others on, which is one for all of them.
const GRANT_OPTION: &str = "GRANT OPTION";

const SYSTEM: [&str; 4] = [
    "mysql.sys",
    "mysql.session",
    "mysql.infoschema",
    "mariadb.sys",
];

/// What somebody has who may do everything.
const POWERS: [&str; 12] = [
    "select", "insert", "update", "delete", "create", "drop", "grant", "super", "shutdown", "file",
    "process", "alter",
];

/// Roles of MariaDB have no host.
fn full_name(user: &str, host: &str) -> String {
    match host {
        "" => user.to_owned(),
        host => format!("{user}@{host}"),
    }
}

fn users_query(version: Version) -> String {
    let powers = POWERS.map(|name| format!("u.{name}_priv = 'Y'"));
    let is_super = format!("({} and u.create_user_priv = 'Y')", powers.join(" and "));
    let (login, group, password, comment, from) = match version.is_maria {
        true => (
            "coalesce(json_value(g.priv, '$.account_locked'), 0) = 0",
            "u.is_role = 'Y'",
            "case when u.plugin in ('', 'mysql_native_password', 'ed25519', 'parsec')
                then if(u.authentication_string = '', 'none', 'set') else 'other' end",
            "''",
            "mysql.user u join mysql.global_priv g on g.user = u.user and g.host = u.host",
        ),
        false => (
            "u.account_locked = 'N'",
            "false",
            "case when u.plugin not in ('caching_sha2_password', 'sha256_password',
                'mysql_native_password') then 'other'
                when u.authentication_string = '' then 'none'
                when u.plugin = 'mysql_native_password' then 'old' else 'set' end",
            "coalesce(json_unquote(json_extract(u.user_attributes, '$.metadata.comment')), '')",
            "mysql.user u",
        ),
    };
    let lifetime = match version.is_maria {
        true => "json_value(g.priv, '$.password_lifetime')",
        false => "u.password_lifetime",
    };
    format!(
        "select u.user, u.host, {login}, {group}, {is_super}, u.create_priv = 'Y',
    u.create_user_priv = 'Y', u.repl_slave_priv = 'Y', u.max_user_connections, {password},
    u.plugin, u.password_expired = 'Y', {lifetime}, {comment}
from {from}"
    )
}

/// Each member with a role, whether it may add others, and whether it has the
/// role as soon as it logs in.
fn members_query(version: Version) -> &'static str {
    match version.is_maria {
        true => {
            "select m.user, m.host, m.role, '', m.admin_option = 'Y', u.default_role = m.role
from mysql.roles_mapping m left join mysql.user u on u.user = m.user and u.host = m.host
order by m.role"
        }
        false => {
            "select e.to_user, e.to_host, e.from_user, e.from_host, e.with_admin_option = 'Y',
    d.user is not null
from mysql.role_edges e left join mysql.default_roles d on d.user = e.to_user
    and d.host = e.to_host and d.default_role_user = e.from_user
    and d.default_role_host = e.from_host
order by e.from_user, e.from_host"
        }
    }
}

/// The roles of the user who asks, for those who may not read the accounts.
async fn own_roles(session: &Session, version: Version) -> Vec<Membership> {
    let sql = match version.is_maria {
        true => {
            "select role_name, '', is_grantable, is_default = 'YES'
from information_schema.applicable_roles where grantee = current_user() order by 1"
        }
        false => {
            "select role_name, role_host, is_grantable, is_default = 'YES'
from information_schema.applicable_roles
where concat(grantee, '@', grantee_host) = current_user() order by 1, 2"
        }
    };
    // Servers from before 8.0.19 don't have it.
    let rows = session.fetch(sql).await.unwrap_or_default();
    let roles = rows.iter().map(|row| Membership {
        role: full_name(row.text(0), row.text(1)),
        admin: row.text(2) == "YES",
        inherit: Some(row.bool(3)),
        ..Membership::default()
    });
    roles.collect()
}

pub async fn read(session: &Session) -> Result<Roles, QueryError> {
    let version = Version::of(session.server());
    let current = session.fetch("select current_user()").await?;
    let current = current.iter().next().map(|row| row.text(0).to_owned());
    let current = current.unwrap_or_default();
    let own = grants_of(session, &current).await?;
    let everywhere = own
        .grants
        .iter()
        .filter(|grant| grant.object.kind == GrantKind::Everywhere);
    let can_create = everywhere
        .flat_map(|grant| &grant.privileges)
        .any(|(name, _)| name == "CREATE USER");
    let alone = |current: String, member_of| Roles {
        roles: vec![RoleDetails {
            name: current.clone(),
            is_limited: !can_create,
            member_of,
            ..RoleDetails::default()
        }],
        current,
        is_superuser: false,
        can_create,
        note: Some(
            "Only you are listed: this user may not read the accounts, which are in the \
             database mysql."
                .into(),
        ),
    };
    let Some(users) = if_allowed(session, &users_query(version)).await? else {
        let member_of = own_roles(session, version).await;
        return Ok(alone(current, member_of));
    };
    let Some(members) = if_allowed(session, members_query(version)).await? else {
        let member_of = own_roles(session, version).await;
        return Ok(alone(current, member_of));
    };
    let mut roles: Vec<_> = users
        .iter()
        .filter(|row| !(version.is_maria && row.text(0) == PUBLIC))
        .map(|row| {
            let is_group = row.bool(3);
            let mut notes = Vec::new();
            if row.text(9) == "other" {
                notes.push(format!("logs in through {}", row.text(10)));
            }
            // Roles of MySQL are born that way.
            if row.bool(11) && row.bool(2) && !is_group {
                notes.push("password has expired".into());
            }
            if let Some(days) = row.parse::<i64>(12).filter(|days| *days > 0) {
                notes.push(format!("needs a new password every {days} days"));
            }
            let comment = row.text(13);
            let name = full_name(row.text(0), row.text(1));
            RoleDetails {
                is_limited: !can_create && name == current,
                name,
                can_login: row.bool(2) && !is_group,
                is_group,
                superuser: row.bool(4),
                create_databases: row.bool(5),
                create_roles: row.bool(6),
                replication: row.bool(7),
                // 0 stands for no limit.
                connection_limit: row.parse(8).filter(|limit| *limit > 0),
                password: match row.text(9) {
                    "none" => PasswordState::None,
                    "old" => PasswordState::Weak,
                    "set" => PasswordState::Set,
                    _ => PasswordState::Unknown,
                },
                comment: (!comment.is_empty()).then(|| comment.to_owned()),
                is_system: SYSTEM.contains(&row.text(0)),
                notes,
                ..RoleDetails::default()
            }
        })
        .collect();
    roles.sort_by(|a, b| a.name.cmp(&b.name));
    for row in members.iter() {
        let member = full_name(row.text(0), row.text(1));
        if let Some(role) = roles.iter_mut().find(|role| role.name == member) {
            role.member_of.push(Membership {
                role: full_name(row.text(2), row.text(3)),
                admin: row.bool(4),
                inherit: Some(row.bool(5)),
                ..Membership::default()
            });
        }
    }
    let is_superuser = roles
        .iter()
        .any(|role| role.name == current && role.superuser);
    Ok(Roles {
        roles,
        is_superuser,
        can_create,
        current,
        note: None,
    })
}

// --- What was granted ---

pub async fn grants(session: &Session, grantee: &Grantee) -> Result<Grants, QueryError> {
    let name = match grantee {
        Grantee::Everyone => PUBLIC,
        Grantee::Role(name) => name,
    };
    let mut grants = grants_of(session, name).await?;
    if !is_maria(session.server()) {
        let rows = session.fetch("show privileges").await?;
        // Those that components of the server add have such names.
        let names = rows.iter().map(|row| row.text(0).to_owned());
        let mut names: Vec<_> = names
            .filter(|name| !name.contains(|c: char| c.is_ascii_lowercase()))
            .collect();
        names.sort();
        grants.offered = vec![(GrantKind::ServerItself, names)];
        let rows = session.fetch("select @@partial_revokes").await;
        if rows.is_ok_and(|rows| rows.iter().any(|row| row.bool(0))) {
            grants.notes.push(
                "This server has partial_revokes switched on. It takes the names of databases \
                 with _ or % in them as they are written, so grant on those by hand."
                    .into(),
            );
        }
    }
    Ok(grants)
}

async fn grants_of(session: &Session, name: &str) -> Result<Grants, QueryError> {
    let is_public = name == PUBLIC && is_maria(session.server());
    let quoted = match is_public {
        true => PUBLIC.to_owned(),
        false => account(name),
    };
    let rows = match session.fetch(&format!("show grants for {quoted}")).await {
        Ok(rows) => rows,
        // Nobody granted everyone anything yet.
        Err(error) if is_public && error.code.as_deref() == Some("1141") => Default::default(),
        Err(error) => return Err(error),
    };
    let lines = rows.iter().map(|row| row.text(0));
    Ok(collect(lines, name, is_maria(session.server())))
}

/// One line of `SHOW GRANTS`. It can also hold the hash of a password, which
/// is left out here.
#[derive(Debug, Default, PartialEq)]
struct Line {
    is_revoked: bool,
    /// Each with its columns.
    privileges: Vec<(String, Vec<String>)>,
    /// `FUNCTION` or `PROCEDURE`.
    what: String,
    /// `None` for `*`.
    schema: Option<String>,
    name: Option<String>,
    grantee: String,
    has_option: bool,
}

/// `None` for lines about something else, such as roles.
fn line(sql: &str) -> Option<Line> {
    let mut tokens = tokens(sql, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| (token.kind, &sql[token.range]));
    let mut line = Line {
        is_revoked: match tokens.next()?.1 {
            "GRANT" => false,
            "REVOKE" => true,
            _ => return None,
        },
        ..Line::default()
    };
    let mut words: Vec<&str> = Vec::new();
    let mut columns = Vec::new();
    let mut is_in_columns = false;
    loop {
        let (kind, text) = tokens.next()?;
        match text {
            "(" => is_in_columns = true,
            ")" => is_in_columns = false,
            "," if is_in_columns => {}
            "," | "ON" => {
                line.privileges
                    .push((words.join(" "), std::mem::take(&mut columns)));
                words.clear();
                if text == "ON" {
                    break;
                }
            }
            _ if is_in_columns => columns.push(unquoted(text)),
            _ if kind == TokenKind::Word => words.push(text),
            // The name of a role.
            _ => return None,
        }
    }
    let mut path = Vec::new();
    loop {
        let (kind, text) = tokens.next()?;
        match (kind, text) {
            (TokenKind::Word, "TO" | "FROM") => break,
            (TokenKind::Word, "FUNCTION" | "PROCEDURE" | "PACKAGE" | "BODY") => {
                if !line.what.is_empty() {
                    line.what.push(' ');
                }
                line.what.push_str(text);
            }
            (_, ".") => {}
            (_, "*") => path.push(None),
            // Such as the `@` of a proxy.
            (TokenKind::Symbol, _) => return None,
            _ => path.push(Some(unquoted(text))),
        }
    }
    [line.schema, line.name] = path.try_into().ok()?;
    line.grantee = unquoted(tokens.next()?.1);
    let mut last = [""; 2];
    while let Some((_, text)) = tokens.next() {
        if text == "@" {
            line.grantee = format!("{}@{}", line.grantee, unquoted(tokens.next()?.1));
        }
        line.has_option |= last == ["WITH", "GRANT"] && text == "OPTION";
        last = [last[1], text];
    }
    Some(line)
}

fn collect<'a>(lines: impl Iterator<Item = &'a str>, name: &str, is_maria: bool) -> Grants {
    let mut grants = Grants::default();
    // Always there, as they are the first thing to know about somebody.
    grants.add(GrantKind::Everywhere, "", "", None);
    if !is_maria {
        grants.add(GrantKind::ServerItself, "", "", None);
    }
    for line in lines.filter_map(line) {
        // MariaDB adds what comes from roles.
        if line.grantee != name {
            continue;
        }
        let (schema, object) = (line.schema.as_deref(), line.name.as_deref());
        if line.is_revoked {
            let names = line.privileges.iter().map(|(name, _)| name.to_lowercase());
            grants.notes.push(format!(
                "Not in {}: {}",
                schema.unwrap_or("*"),
                names.collect::<Vec<_>>().join(", ")
            ));
            continue;
        }
        let kind = match (schema, object, line.what.as_str()) {
            (None, ..) => GrantKind::Everywhere,
            (_, None, _) => GrantKind::Schema,
            (.., "") => GrantKind::Table,
            (.., "FUNCTION") => GrantKind::Routine,
            (.., "PROCEDURE") => GrantKind::Procedure,
            // The packages of MariaDB aren't shown anywhere else either.
            _ => continue,
        };
        let (schema, object, pattern) = match (schema, object) {
            (Some(pattern), None) => {
                let (name, is_pattern) = plain_name(pattern);
                (String::new(), name, is_pattern.then_some(PATTERN))
            }
            (schema, object) => (
                schema.unwrap_or_default().to_owned(),
                object.unwrap_or_default().to_owned(),
                None,
            ),
        };
        let all = privileges_of(is_maria, kind);
        let mut own: Vec<(String, bool)> = Vec::new();
        let mut is_special = false;
        for (privilege, columns) in line.privileges {
            if privilege == "USAGE" {
                continue;
            }
            if privilege == "ALL PRIVILEGES" || privilege == "ALL" {
                let all = all.iter().filter(|name| **name != GRANT_OPTION);
                own.extend(all.map(|name| ((*name).to_owned(), false)));
                continue;
            }
            for column in &columns {
                grants
                    .add(GrantKind::Column, &schema, &object, Some(column))
                    .push((privilege.clone(), false));
            }
            if !columns.is_empty() {
                continue;
            }
            // Each of these has the right to be passed on for itself.
            if kind == GrantKind::Everywhere && !is_maria && !all.contains(&privilege.as_str()) {
                grants
                    .add(GrantKind::ServerItself, "", "", None)
                    .push((privilege, line.has_option));
                is_special = true;
                continue;
            }
            own.push((privilege, false));
        }
        if line.has_option && !is_special {
            own.push((GRANT_OPTION.into(), false));
        }
        if !own.is_empty() {
            grants.add(kind, &schema, &object, pattern).extend(own);
        }
    }
    for grant in &mut grants.grants {
        grant.privileges.sort();
        grant.privileges.dedup();
    }
    grants.grants.sort_by(|a, b| a.object.cmp(&b.object));
    grants
}

impl Grants {
    /// The privileges on an object, to add some.
    fn add(
        &mut self,
        kind: GrantKind,
        schema: &str,
        name: &str,
        detail: Option<&str>,
    ) -> &mut Vec<(String, bool)> {
        let object = GrantObject {
            kind,
            name: ObjectName::new(schema, name),
            detail: detail.map(str::to_owned),
        };
        let known = self.grants.iter().position(|grant| grant.object == object);
        let ix = known.unwrap_or_else(|| {
            self.grants.push(Grant {
                object,
                privileges: Vec::new(),
                is_owner: false,
            });
            self.grants.len() - 1
        });
        &mut self.grants[ix].privileges
    }
}

/// Marks a database whose name stands for several, as in `shop_%`.
const PATTERN: &str = "a pattern";

/// The database that a grant names, and whether it is a pattern. `_` and `%`
/// stand for other characters there unless they have a backslash.
fn plain_name(pattern: &str) -> (String, bool) {
    let mut name = String::new();
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some('_' | '%')) => name.extend(chars.next()),
            ('_' | '%', _) => return (pattern.to_owned(), true),
            _ => name.push(c),
        }
    }
    (name, false)
}

pub async fn grantable(session: &Session, kind: GrantKind) -> Result<Vec<GrantObject>, QueryError> {
    let own = "('information_schema', 'performance_schema')";
    let sql = match kind {
        GrantKind::Schema => format!(
            "select '', schema_name, null from information_schema.schemata
where schema_name not in {own} order by schema_name in ('mysql', 'sys'), 2"
        ),
        GrantKind::Table => format!(
            "select table_schema, table_name, null from information_schema.tables
where table_schema not in {own} and table_type <> 'SEQUENCE'
order by table_schema in ('mysql', 'sys'), 1, 2"
        ),
        GrantKind::Column => "select table_schema, table_name, column_name
from information_schema.columns
where table_schema not in ('information_schema', 'performance_schema', 'mysql', 'sys')
order by table_schema, table_name, ordinal_position"
            .to_owned(),
        GrantKind::Routine | GrantKind::Procedure => {
            let what = match kind {
                GrantKind::Routine => "FUNCTION",
                _ => "PROCEDURE",
            };
            format!(
                "select routine_schema, routine_name, null from information_schema.routines
where routine_type = '{what}' and routine_schema <> 'sys' order by 1, 2"
            )
        }
        _ => return Ok(Vec::new()),
    };
    let rows = session.fetch(&format!("{sql} limit {MOST}")).await?;
    let objects = rows.iter().map(|row| GrantObject {
        kind,
        name: ObjectName::new(row.text(0), row.text(1)),
        detail: row.string(2),
    });
    Ok(objects.collect())
}

pub fn privileges(server: &ServerInfo, kind: GrantKind) -> &'static [&'static str] {
    privileges_of(is_maria(server), kind)
}

fn privileges_of(is_maria: bool, kind: GrantKind) -> &'static [&'static str] {
    match (kind, is_maria) {
        (GrantKind::Everywhere, false) => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "CREATE",
            "DROP",
            "ALTER",
            "INDEX",
            "REFERENCES",
            "TRIGGER",
            "CREATE VIEW",
            "SHOW VIEW",
            "CREATE ROUTINE",
            "ALTER ROUTINE",
            "EXECUTE",
            "EVENT",
            "CREATE TEMPORARY TABLES",
            "LOCK TABLES",
            "SHOW DATABASES",
            "PROCESS",
            "RELOAD",
            "FILE",
            "SHUTDOWN",
            "SUPER",
            "REPLICATION CLIENT",
            "REPLICATION SLAVE",
            "CREATE TABLESPACE",
            "CREATE USER",
            "CREATE ROLE",
            "DROP ROLE",
            GRANT_OPTION,
        ],
        (GrantKind::Everywhere, true) => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "DELETE HISTORY",
            "CREATE",
            "DROP",
            "ALTER",
            "INDEX",
            "REFERENCES",
            "TRIGGER",
            "CREATE VIEW",
            "SHOW VIEW",
            "CREATE ROUTINE",
            "ALTER ROUTINE",
            "EXECUTE",
            "EVENT",
            "CREATE TEMPORARY TABLES",
            "LOCK TABLES",
            "SHOW DATABASES",
            "PROCESS",
            "RELOAD",
            "FILE",
            "SHUTDOWN",
            "SUPER",
            "BINLOG MONITOR",
            "BINLOG ADMIN",
            "BINLOG REPLAY",
            "REPLICATION SLAVE",
            "REPLICATION SLAVE ADMIN",
            "REPLICATION MASTER ADMIN",
            "SLAVE MONITOR",
            "CONNECTION ADMIN",
            "FEDERATED ADMIN",
            "READ_ONLY ADMIN",
            "SET USER",
            "CREATE TABLESPACE",
            "CREATE USER",
            GRANT_OPTION,
        ],
        (GrantKind::Schema, _) => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "CREATE",
            "DROP",
            "ALTER",
            "INDEX",
            "REFERENCES",
            "TRIGGER",
            "CREATE VIEW",
            "SHOW VIEW",
            "CREATE ROUTINE",
            "ALTER ROUTINE",
            "EXECUTE",
            "EVENT",
            "CREATE TEMPORARY TABLES",
            "LOCK TABLES",
            GRANT_OPTION,
        ],
        (GrantKind::Table, _) => &[
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "CREATE",
            "DROP",
            "ALTER",
            "INDEX",
            "REFERENCES",
            "TRIGGER",
            "CREATE VIEW",
            "SHOW VIEW",
            GRANT_OPTION,
        ],
        (GrantKind::Column, _) => &["SELECT", "INSERT", "UPDATE", "REFERENCES"],
        (GrantKind::Routine | GrantKind::Procedure, _) => {
            &["EXECUTE", "ALTER ROUTINE", GRANT_OPTION]
        }
        _ => &[],
    }
}

pub fn change_grants(grantee: &Grantee, changes: &[GrantChange]) -> Vec<String> {
    let grantee = match grantee {
        Grantee::Everyone => "public".to_owned(),
        Grantee::Role(name) => account(name),
    };
    let mut groups: Vec<(&GrantObject, GrantAction, Vec<String>)> = Vec::new();
    for change in changes {
        let (object, action) = (&change.object, change.action);
        let mut privilege = change.privilege.to_lowercase();
        if let (GrantKind::Column, Some(column)) = (object.kind, &object.detail) {
            privilege = format!("{privilege} ({})", super::identifier(column));
        }
        // MySQL takes everything away, also on databases and tables, if this is
        // in one statement with all the others.
        let is_alone = |name: &str| action == GrantAction::Revoke && name == "grant option";
        let known = groups.iter_mut().find(|(other, does, names)| {
            *other == object
                && *does == action
                && !is_alone(&privilege)
                && !names.iter().any(|name| is_alone(name))
        });
        match known {
            Some((.., privileges)) => privileges.push(privilege),
            None => groups.push((object, action, vec![privilege])),
        }
    }
    // Taking away comes first, so that nothing just granted gets lost.
    groups.sort_by_key(|(_, action, _)| *action);
    groups
        .into_iter()
        .map(|(object, action, privileges)| {
            let (on, privileges) = (target(object), privileges.join(", "));
            match action {
                GrantAction::Grant => format!("grant {privileges} on {on} to {grantee}"),
                GrantAction::GrantWithOption => {
                    format!("grant {privileges} on {on} to {grantee} with grant option")
                }
                GrantAction::Revoke => format!("revoke {privileges} on {on} from {grantee}"),
                GrantAction::RevokeOption => {
                    format!("revoke grant option on {on} from {grantee}")
                }
            }
        })
        .collect()
}

/// What follows `ON`.
fn target(object: &GrantObject) -> String {
    let ObjectName { schema, name } = &object.name;
    match object.kind {
        GrantKind::Everywhere | GrantKind::ServerItself => "*.*".to_owned(),
        GrantKind::Schema => {
            let name = match object.detail {
                Some(_) => name.clone(),
                None => name.replace('_', "\\_").replace('%', "\\%"),
            };
            format!("{}.*", super::identifier(&name))
        }
        GrantKind::Routine => format!("function {}", qualified(schema, name)),
        GrantKind::Procedure => format!("procedure {}", qualified(schema, name)),
        _ => qualified(schema, name),
    }
}

// --- Changing accounts ---

/// Whether MariaDB should make a role of it, which can do nothing but be
/// granted to others.
fn is_bare(server: &ServerInfo, before: Option<&RoleDetails>, role: &RoleDetails) -> bool {
    is_maria(server) && before.map_or(!role.can_login, |role| role.is_group)
}

/// The name as the server keeps it: accounts have a host, and without one they
/// may come from everywhere.
pub fn name_of(server: &ServerInfo, before: Option<&RoleDetails>, role: &RoleDetails) -> String {
    match is_bare(server, before, role) || role.name.contains('@') {
        true => role.name.clone(),
        false => format!("{}@%", role.name),
    }
}

pub fn change(
    server: &ServerInfo,
    before: Option<&RoleDetails>,
    after: &RoleDetails,
    password: &PasswordChange,
) -> Vec<String> {
    let is_maria = is_maria(server);
    if before.is_some_and(|role| role.is_limited) {
        return own_password(is_maria, password).into_iter().collect();
    }
    let is_bare = is_bare(server, before, after);
    let name = account(&name_of(server, before, after));
    let mut statements = Vec::new();
    let mut options: Vec<String> = Vec::new();
    // What a new account has unless one says otherwise.
    let fresh = RoleDetails {
        can_login: after.can_login,
        ..RoleDetails::default()
    };
    let old = before.unwrap_or(&fresh);
    if !is_bare {
        options.extend(password_option(is_maria, server.major, password));
        if old.connection_limit != after.connection_limit {
            let limit = after.connection_limit.unwrap_or_default();
            options.push(format!("with max_user_connections {limit}"));
        }
        if old.can_login != after.can_login {
            let state = if after.can_login { "unlock" } else { "lock" };
            options.push(format!("account {state}"));
        }
        if !is_maria && old.comment != after.comment {
            let comment = after.comment.as_deref().unwrap_or_default();
            options.push(format!("comment {}", literal(comment)));
        }
    }
    let options = options.join(" ");
    match before {
        None if after.can_login && options.is_empty() => {
            statements.push(format!("create user {name}"));
        }
        None if after.can_login => statements.push(format!("create user {name} {options}")),
        None => {
            statements.push(format!("create role {name}"));
            if !options.is_empty() {
                statements.push(format!("alter user {name} {options}"));
            }
        }
        Some(before) => {
            if before.name != name_of(server, Some(before), after) && !is_bare {
                statements.push(format!("rename user {} to {name}", account(&before.name)));
            }
            if !options.is_empty() {
                statements.push(format!("alter user {name} {options}"));
            }
        }
    }
    memberships(is_maria, &name, old, after, &mut statements);
    statements
}

fn memberships(
    is_maria: bool,
    member: &str,
    old: &RoleDetails,
    new: &RoleDetails,
    out: &mut Vec<String>,
) {
    let find = |role: &RoleDetails, name: &str| {
        let found = role.member_of.iter().find(|other| other.role == name);
        found.cloned()
    };
    // Those that count from the login on. They are lost with the membership.
    let mut kept: Vec<String> = Vec::new();
    for before in &old.member_of {
        let group = account(&before.role);
        let after = find(new, &before.role);
        let is_kept = match &after {
            None => {
                out.push(format!("revoke {group} from {member}"));
                false
            }
            Some(after) if before.admin && !after.admin => {
                match is_maria {
                    true => out.push(format!("revoke admin option for {group} from {member}")),
                    // There is no way to take only that.
                    false => {
                        out.push(format!("revoke {group} from {member}"));
                        out.push(format!("grant {group} to {member}"));
                    }
                }
                is_maria
            }
            Some(after) => {
                if after.admin && !before.admin {
                    out.push(format!("grant {group} to {member} with admin option"));
                }
                true
            }
        };
        if is_kept && before.inherit == Some(true) {
            kept.push(group);
        }
    }
    for membership in &new.member_of {
        if find(old, &membership.role).is_none() {
            let option = if membership.admin {
                " with admin option"
            } else {
                ""
            };
            let group = account(&membership.role);
            out.push(format!("grant {group} to {member}{option}"));
        }
    }
    // Roles have those of others in any case.
    if !new.can_login {
        return;
    }
    let wanted = new.member_of.iter();
    let wanted = wanted.filter(|membership| membership.inherit.unwrap_or(true));
    let wanted: Vec<_> = wanted.map(|membership| account(&membership.role)).collect();
    if wanted == kept {
        return;
    }
    out.push(match (is_maria, wanted.is_empty()) {
        (true, true) => format!("set default role none for {member}"),
        // It can only have one.
        (true, false) => format!("set default role {} for {member}", wanted[0]),
        (false, true) => format!("alter user {member} default role none"),
        (false, false) => format!("alter user {member} default role {}", wanted.join(", ")),
    });
}

/// What everybody may do. MySQL only takes the password itself here, and hides
/// it in its logs.
fn own_password(is_maria: bool, change: &PasswordChange) -> Option<String> {
    let password = match change {
        PasswordChange::Keep => return None,
        PasswordChange::Remove => String::new(),
        PasswordChange::Set(password) if is_maria => native_hash(password),
        PasswordChange::Set(password) => password.reveal().to_owned(),
    };
    Some(format!("set password = {}", literal(&password)))
}

/// What `mysql_native_password` keeps.
fn native_hash(password: &Password) -> String {
    let sha1 = |bytes: &[u8]| digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, bytes);
    let hash = sha1(sha1(password.reveal().as_bytes()).as_ref());
    let hex = hash.as_ref().iter().map(|byte| format!("{byte:02X}"));
    format!("*{}", hex.collect::<String>())
}

/// Hashed here, so that neither the network nor the logs of the server ever
/// see it.
fn password_option(is_maria: bool, major: u32, change: &PasswordChange) -> Option<String> {
    match change {
        PasswordChange::Keep => None,
        // An empty one lets everybody in, which is what is asked for.
        PasswordChange::Remove => Some("identified by ''".into()),
        PasswordChange::Set(password) if is_maria => Some(format!(
            "identified by password '{}'",
            native_hash(password)
        )),
        PasswordChange::Set(password) if major < 8 => Some(format!(
            "identified with mysql_native_password as '{}'",
            native_hash(password)
        )),
        PasswordChange::Set(password) => {
            let hash = caching_sha2(password.reveal().as_bytes(), &salt());
            Some(format!(
                "identified with caching_sha2_password as {}",
                literal(&hash)
            ))
        }
    }
}

const ALPHABET: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn salt() -> [u8; 20] {
    let mut salt = [0; 20];
    // It only fails if the system has no random numbers at all.
    let _ = SystemRandom::new().fill(&mut salt);
    salt.map(|byte| ALPHABET[usize::from(byte % 64)])
}

/// What the server keeps for `caching_sha2_password`: `$A$`, the rounds in
/// thousands, the salt, and the hash of `crypt` with SHA-256.
fn caching_sha2(password: &[u8], salt: &[u8]) -> String {
    let hash = sha256_crypt(password, salt, 5000);
    format!("$A$005${}{hash}", String::from_utf8_lossy(salt))
}

/// The hash of <https://www.akkadia.org/drepper/SHA-crypt.txt>, but with the
/// whole salt instead of its first 16 bytes, as MySQL does it.
fn sha256_crypt(password: &[u8], salt: &[u8], rounds: usize) -> String {
    let sha = |parts: &[&[u8]]| {
        let mut context = digest::Context::new(&digest::SHA256);
        parts.iter().for_each(|part| context.update(part));
        context.finish()
    };
    let stretch = |digest: &[u8], len: usize| -> Vec<u8> {
        digest.iter().copied().cycle().take(len).collect()
    };
    let alternate = sha(&[password, salt, password]);
    let mut context = digest::Context::new(&digest::SHA256);
    context.update(password);
    context.update(salt);
    context.update(&stretch(alternate.as_ref(), password.len()));
    let mut bits = password.len();
    while bits > 0 {
        match bits & 1 {
            1 => context.update(alternate.as_ref()),
            _ => context.update(password),
        }
        bits >>= 1;
    }
    let mut hash = context.finish();
    let many = |bytes: &[u8], times: usize| sha(&vec![bytes; times]);
    let p = stretch(many(password, password.len()).as_ref(), password.len());
    let times = 16 + usize::from(hash.as_ref()[0]);
    let s = stretch(many(salt, times).as_ref(), salt.len());
    for round in 0..rounds {
        let is_odd = round % 2 == 1;
        let old = hash.as_ref().to_vec();
        let mut parts: Vec<&[u8]> = vec![if is_odd { &p } else { &old }];
        if !round.is_multiple_of(3) {
            parts.push(&s);
        }
        if !round.is_multiple_of(7) {
            parts.push(&p);
        }
        parts.push(if is_odd { &old } else { &p });
        hash = sha(&parts);
    }
    let hash = hash.as_ref();
    let mut out = String::new();
    let mut encode = |bytes: [u8; 3], letters: usize| {
        let mut bits = u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
        for _ in 0..letters {
            out.push(char::from(ALPHABET[(bits & 63) as usize]));
            bits >>= 6;
        }
    };
    let (mut a, mut b, mut c) = (0, 10, 20);
    for _ in 0..10 {
        encode([hash[a], hash[b], hash[c]], 4);
        (a, b, c) = (c + 1, a + 1, b + 1);
    }
    encode([0, hash[31], hash[30]], 3);
    out
}

pub fn drop_role(name: &str) -> Vec<String> {
    // Only roles of MariaDB have no host.
    let what = if name.contains('@') { "user" } else { "role" };
    vec![format!("drop {what} {}", account(name))]
}

/// What runs with the rights of an account, and fails without it.
pub async fn ties(session: &Session, name: &str) -> Result<Vec<Tie>, QueryError> {
    let sources = [
        ("views", "table_schema"),
        ("routines", "routine_schema"),
        ("triggers", "trigger_schema"),
        ("events", "event_schema"),
    ];
    let name = literal(name);
    let each = sources.map(|(table, schema)| {
        format!("select {schema} as place from information_schema.{table} where definer = {name}")
    });
    let sql = format!(
        "select place, count(*) from ({}) found group by place order by place",
        each.join(" union all ")
    );
    let rows = session.fetch(&sql).await?;
    let ties = rows.iter().map(|row| Tie {
        database: row.string(0),
        owns: row.parse(1).unwrap_or_default(),
        granted: 0,
        // One connection sees all databases.
        is_here: true,
    });
    Ok(ties.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialect::redact;

    fn server(version: &str) -> ServerInfo {
        ServerInfo {
            version: version.into(),
            major: version.split('.').next().unwrap().parse().unwrap(),
            ..ServerInfo::default()
        }
    }

    fn mysql() -> ServerInfo {
        server("8.4.3")
    }

    fn maria() -> ServerInfo {
        server("11.8.2-MariaDB")
    }

    fn role(name: &str) -> RoleDetails {
        RoleDetails {
            name: name.into(),
            ..RoleDetails::default()
        }
    }

    fn group(name: &str) -> RoleDetails {
        RoleDetails {
            can_login: false,
            ..role(name)
        }
    }

    fn member(role: &str, admin: bool, inherit: bool) -> Membership {
        Membership {
            role: role.into(),
            admin,
            inherit: Some(inherit),
            ..Membership::default()
        }
    }

    fn keep(server: &ServerInfo, old: Option<&RoleDetails>, new: &RoleDetails) -> Vec<String> {
        change(server, old, new, &PasswordChange::Keep)
    }

    #[test]
    fn hashes_as_the_server_does() {
        // The first example of the description of the hash.
        assert_eq!(
            sha256_crypt(b"Hello world!", b"saltstring", 5000),
            "5B8vYYiY.CVt1RlTTf8KbXBH3hsxY/GNooZaBBGWEc5"
        );
        let password = PasswordChange::Set(Password::new("password"));
        assert_eq!(
            password_option(true, 11, &password).unwrap(),
            "identified by password '*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19'"
        );
    }

    #[test]
    fn passwords_are_hashed_and_hidden() {
        let password = PasswordChange::Set(Password::new("s3cret word"));
        for server in [mysql(), maria(), server("5.7.44")] {
            let sql = change(&server, None, &role("a"), &password).join(";\n");
            assert!(!sql.contains("s3cret"), "{sql}");
            let shown = redact(&sql, &RULES);
            assert!(shown.ends_with("'***'"), "{shown}");
            let me = RoleDetails {
                is_limited: true,
                ..role("a@%")
            };
            let sql = change(&server, Some(&me), &me, &password).join(";\n");
            assert_eq!(redact(&sql, &RULES), "set password = '***'");
        }
    }

    #[test]
    fn accounts_have_a_host() {
        let new = RoleDetails {
            connection_limit: Some(3),
            comment: Some("it's".into()),
            ..role("anna")
        };
        assert_eq!(
            keep(&mysql(), None, &new),
            ["create user `anna`@`%` with max_user_connections 3 comment 'it''s'"]
        );
        // It can't have a comment there.
        assert_eq!(
            keep(&maria(), None, &new),
            ["create user `anna`@`%` with max_user_connections 3"]
        );
        let old = role("anna@%");
        assert_eq!(
            keep(&mysql(), Some(&old), &group("bea@10.%")),
            [
                "rename user `anna`@`%` to `bea`@`10.%`",
                "alter user `bea`@`10.%` account lock",
            ]
        );
        assert_eq!(keep(&mysql(), None, &group("r")), ["create role `r`@`%`"]);
        assert_eq!(keep(&maria(), None, &group("r")), ["create role `r`"]);
        assert!(keep(&maria(), Some(&old), &old).is_empty());
        assert_eq!(drop_role("a@%"), ["drop user `a`@`%`"]);
        assert_eq!(drop_role("r"), ["drop role `r`"]);
    }

    #[test]
    fn roles_that_count_from_the_login_on() {
        let mut old = role("m@%");
        old.member_of = vec![member("a@%", true, true), member("b@%", false, false)];
        let mut new = role("m@%");
        new.member_of = vec![member("a@%", false, true), member("c@%", true, true)];
        assert_eq!(
            keep(&mysql(), Some(&old), &new),
            [
                "revoke `a`@`%` from `m`@`%`",
                "grant `a`@`%` to `m`@`%`",
                "revoke `b`@`%` from `m`@`%`",
                "grant `c`@`%` to `m`@`%` with admin option",
                "alter user `m`@`%` default role `a`@`%`, `c`@`%`",
            ]
        );
        old.member_of = vec![member("a", true, true)];
        new.member_of = vec![member("a", false, false)];
        assert_eq!(
            keep(&maria(), Some(&old), &new),
            [
                "revoke admin option for `a` from `m`@`%`",
                "set default role none for `m`@`%`",
            ]
        );
    }

    #[test]
    fn reads_what_was_granted() {
        let lines = [
            "GRANT SELECT, CREATE USER ON *.* TO `a`@`%` WITH GRANT OPTION",
            "GRANT SYSTEM_USER ON *.* TO `a`@`%`",
            "GRANT BACKUP_ADMIN ON *.* TO `a`@`%` WITH GRANT OPTION",
            "REVOKE SELECT ON `mysql`.* FROM `a`@`%`",
            "GRANT USAGE ON *.* TO `a`@`%` IDENTIFIED BY PASSWORD '*0D3C'",
            "GRANT `r`@`%` TO `a`@`%` WITH ADMIN OPTION",
            "GRANT PROXY ON `rr`@`%` TO `a`@`%`",
            "GRANT ALL PRIVILEGES ON `sh\\_p`.* TO `a`@`%`",
            "GRANT SELECT ON `sh_p`.* TO `a`@`%`",
            "GRANT INSERT, SELECT (`x, y`, `z`) ON `s`.`t` TO `a`@`%` WITH GRANT OPTION",
            "GRANT EXECUTE ON PROCEDURE `s`.`p` TO `a`@`%`",
            "GRANT SELECT ON `other`.* TO `role`",
        ];
        let grants = collect(lines.into_iter(), "a@%", false);
        let shown = grants.grants.iter().map(|grant| {
            let names = grant.privileges.iter().map(|(name, passes)| match passes {
                true => format!("{name}+"),
                false => name.clone(),
            });
            let names: Vec<_> = names.collect();
            match names.len() {
                10.. => format!("{}: {}", grant.object.title(), names.len()),
                _ => format!("{}: {}", grant.object.title(), names.join(",")),
            }
        });
        assert_eq!(
            shown.collect::<Vec<_>>(),
            [
                "every database: CREATE USER,GRANT OPTION,SELECT",
                "the server: BACKUP_ADMIN+,SYSTEM_USER",
                "sh_p: 18",
                "sh_p (a pattern): SELECT",
                "s.t: GRANT OPTION,INSERT",
                "s.t.x, y: SELECT",
                "s.t.z: SELECT",
                "s.p: EXECUTE",
            ]
        );
        assert_eq!(grants.notes, ["Not in mysql: select"]);
    }

    #[test]
    fn grants_one_statement_for_each_object() {
        let object = |kind, schema: &str, name: &str, detail: Option<&str>| GrantObject {
            kind,
            name: ObjectName::new(schema, name),
            detail: detail.map(str::to_owned),
        };
        let change = |object: &GrantObject, privilege: &str, action| GrantChange {
            object: object.clone(),
            privilege: privilege.into(),
            action,
        };
        let schema = object(GrantKind::Schema, "", "a_b", None);
        let pattern = object(GrantKind::Schema, "", "a_b", Some(PATTERN));
        let column = object(GrantKind::Column, "s", "t", Some("A b"));
        let everywhere = object(GrantKind::Everywhere, "", "", None);
        let sql = change_grants(
            &Grantee::Role("r@%".into()),
            &[
                change(&schema, "SELECT", GrantAction::Grant),
                change(&schema, "GRANT OPTION", GrantAction::Grant),
                change(&pattern, "SELECT", GrantAction::Revoke),
                change(&column, "SELECT", GrantAction::Grant),
                change(&column, "UPDATE", GrantAction::Grant),
                change(&everywhere, "PROCESS", GrantAction::Grant),
            ],
        );
        assert_eq!(
            sql,
            [
                "revoke select on `a_b`.* from `r`@`%`",
                "grant select, grant option on `a\\_b`.* to `r`@`%`",
                "grant select (`A b`), update (`A b`) on `s`.`t` to `r`@`%`",
                "grant process on *.* to `r`@`%`",
            ]
        );
        let all = change_grants(
            &Grantee::Role("r@%".into()),
            &[
                change(&everywhere, "SELECT", GrantAction::Revoke),
                change(&everywhere, "GRANT OPTION", GrantAction::Revoke),
                change(&everywhere, "PROCESS", GrantAction::Revoke),
            ],
        );
        assert_eq!(
            all,
            [
                "revoke select, process on *.* from `r`@`%`",
                "revoke grant option on *.* from `r`@`%`",
            ]
        );
        let everyone = change_grants(
            &Grantee::Everyone,
            &[change(&schema, "SELECT", GrantAction::Grant)],
        );
        assert_eq!(everyone, ["grant select on `a\\_b`.* to public"]);
    }
}
