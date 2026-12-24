use otterbase_core::{
    Password, Session,
    admin::{
        GrantAction, GrantChange, GrantKind, GrantObject, Grantee, Grants, Membership,
        PasswordChange, PasswordState, RoleDetails, Roles,
    },
    catalog::ObjectName,
};

use crate::common::{block_on, fetch, run};
use crate::{Server, admin, database, on_each};

fn read(session: &Session) -> Roles {
    block_on(admin(session).roles(session)).unwrap()
}

fn find(session: &Session, name: &str) -> RoleDetails {
    let roles = read(session).roles;
    roles.into_iter().find(|role| role.name == name).unwrap()
}

fn grants(session: &Session, name: &str) -> Grants {
    let grantee = Grantee::Role(name.into());
    block_on(admin(session).grants(session, &grantee)).unwrap()
}

/// `select+ insert` for one object, or `None`.
fn granted(grants: &Grants, title: &str) -> Option<String> {
    let grant = grants.grants.iter().find(|it| it.object.title() == title)?;
    let names = grant.privileges.iter().map(|(name, _)| name.to_lowercase());
    Some(names.collect::<Vec<_>>().join(", "))
}

/// Saves a role as the interface does.
fn save(
    session: &Session,
    before: Option<&RoleDetails>,
    after: &RoleDetails,
    password: &PasswordChange,
) -> RoleDetails {
    let (admin, server) = (admin(session), session.server());
    let statements = admin.change_role(server, before, after, password);
    for sql in &statements {
        run(session, sql);
    }
    let saved = find(session, &admin.role_name(server, before, after));
    let again = admin.change_role(server, Some(&saved), &saved, &PasswordChange::Keep);
    assert!(again.is_empty(), "{again:?}");
    saved
}

fn clean_up(session: &Session, names: &[&str]) {
    for name in names {
        for what in ["user", "role"] {
            let _ = fetch(session, &format!("drop {what} if exists {name}"));
        }
    }
}

fn role(name: &str) -> RoleDetails {
    RoleDetails {
        name: name.into(),
        ..RoleDetails::default()
    }
}

fn set(password: &str) -> PasswordChange {
    PasswordChange::Set(Password::new(password))
}

#[test]
fn accounts_from_the_first_to_the_last_day() {
    on_each(|server: &Server, session| {
        clean_up(
            session,
            &["ro_anna", "ro_bea@'127.%'", "ro_bea@'%'", "ro_group"],
        );
        let new = RoleDetails {
            connection_limit: Some(7),
            comment: (!server.is_maria).then(|| "it's \\ \"her\"".into()),
            ..role("ro_anna")
        };
        // Long ones, and those with letters of more than one byte, are hashed
        // in more than one step.
        let passwords = ["x", "it's a \\ pässwörd 🦦", &"long".repeat(20)];
        let mut anna = save(session, None, &new, &set("first"));
        assert_eq!(anna.name, "ro_anna@%");
        assert_eq!(anna.connection_limit, Some(7));
        assert_eq!(anna.comment, new.comment);
        assert_eq!(anna.password, PasswordState::Set);
        assert!(anna.can_login && !anna.superuser && !anna.create_roles);
        for password in passwords {
            anna = save(session, Some(&anna), &anna, &set(password));
            let encoded: String = password.bytes().map(|b| format!("%{b:02X}")).collect();
            let login = server.try_session_as(&format!("ro_anna:{encoded}"));
            let own = login.unwrap_or_else(|error| panic!("{password}: {}", error.message));
            assert!(server.try_session_as("ro_anna:wrong").is_err());
            // Without a look at the accounts, one only sees oneself.
            let roles = read(&own);
            assert_eq!(roles.current, "ro_anna@%");
            assert_eq!(roles.roles.len(), 1);
            assert!(roles.note.is_some() && !roles.can_create);
        }

        // Everybody may change the own password.
        run(session, "alter user ro_anna identified by 'mine'");
        let own = server.session_as("ro_anna:mine");
        let me = find(&own, "ro_anna@%");
        assert!(me.is_limited);
        save(&own, Some(&me), &me, &set("it's new"));
        assert!(server.try_session_as("ro_anna:it's%20new").is_ok());
        assert!(server.try_session_as("ro_anna:mine").is_err());

        let renamed = RoleDetails {
            name: "ro_bea@127.%".into(),
            can_login: false,
            connection_limit: None,
            comment: None,
            ..anna.clone()
        };
        let bea = save(session, Some(&anna), &renamed, &PasswordChange::Remove);
        assert!(!bea.can_login && !bea.is_group);
        assert_eq!(bea.password, PasswordState::None);
        assert_eq!((bea.connection_limit, &bea.comment), (None, &None));
        assert!(server.try_session_as("ro_bea").is_err());

        let new = RoleDetails {
            can_login: false,
            ..role("ro_group")
        };
        let group = save(session, None, &new, &PasswordChange::Keep);
        assert_eq!(group.is_group, server.is_maria);
        assert!(!group.can_login);
        for name in [&group.name, &bea.name] {
            for sql in admin(session).drop_role(name, None) {
                run(session, &sql);
            }
        }
        let left = read(session).roles;
        assert!(!left.iter().any(|role| role.name.starts_with("ro_")));
    });
}

#[test]
fn members_get_what_their_roles_have() {
    on_each(|server, session| {
        clean_up(session, &["mb_a", "mb_b", "mb_user"]);
        run(session, "create role mb_a; create role mb_b");
        let group = |name: &str| match server.is_maria {
            true => name.to_owned(),
            false => format!("{name}@%"),
        };
        run(session, "grant process on *.* to mb_a");
        let member = |name: &str, admin, inherit| Membership {
            role: group(name),
            admin,
            inherit: Some(inherit),
            ..Membership::default()
        };
        let mut new = role("mb_user");
        new.member_of = vec![member("mb_a", true, true), member("mb_b", false, false)];
        let mut user = save(session, None, &new, &set("pw"));
        assert_eq!(user.member_of, new.member_of);
        // One sees one's own without a look at the accounts, too.
        let roles = read(&server.session_as("mb_user:pw"));
        assert!(roles.note.is_some());
        assert_eq!(roles.roles[0].member_of, new.member_of);
        let active = |expected: &str| {
            let own = server.session_as("mb_user:pw");
            let rows = fetch(&own, "select current_role()").unwrap();
            let role = rows.iter().next().unwrap().text(0).replace('`', "");
            assert_eq!(role, expected);
        };
        active(&group("mb_a"));
        // Only the right to add others goes, not what counts from the login on.
        let before = user.clone();
        user.member_of[0].admin = false;
        user = save(session, Some(&before), &user, &PasswordChange::Keep);
        assert!(!user.member_of[0].admin && user.member_of[0].inherit == Some(true));
        active(&group("mb_a"));
        let before = user.clone();
        user.member_of = vec![member("mb_b", true, true)];
        user = save(session, Some(&before), &user, &PasswordChange::Keep);
        assert_eq!(user.member_of, [member("mb_b", true, true)]);
        active(&group("mb_b"));
        clean_up(session, &["mb_a", "mb_b", "mb_user"]);
    });
}

#[test]
fn everything_that_can_be_granted() {
    on_each(|server, session| {
        database(session, "gr_a_b");
        run(
            session,
            "create table t (`a b` int, c int);
             create function f() returns int deterministic return 1;
             create procedure p() select 1;
             drop database if exists grxaxb; create database grxaxb",
        );
        clean_up(session, &["gr_user"]);
        run(session, "create user gr_user");
        let admin = admin(session);
        let name = "gr_user@%";
        let everything = |on: bool| -> Vec<GrantChange> {
            let now = grants(session, name);
            let terms = admin.terms(session.server());
            let mut objects: Vec<GrantObject> = now
                .grants
                .iter()
                .map(|grant| grant.object.clone())
                .collect();
            // With all of them on a table, the server is silent about columns.
            let kinds = terms.roles.kinds.iter().map(|(kind, _)| *kind);
            for kind in kinds.filter(|kind| *kind != GrantKind::Column) {
                let all = block_on(admin.grantable(session, kind)).unwrap();
                let found = all.into_iter().filter(|object| {
                    object.name.schema == "gr_a_b"
                        || (object.name.schema.is_empty() && object.name.name == "gr_a_b")
                });
                let found: Vec<_> = found.collect();
                assert!(!found.is_empty(), "{kind:?}");
                objects.extend(
                    found
                        .into_iter()
                        .filter(|object| !objects.contains(object))
                        .collect::<Vec<_>>(),
                );
            }
            let change = |object: &GrantObject, privilege: String| GrantChange {
                object: object.clone(),
                privilege,
                action: match on {
                    true => GrantAction::Grant,
                    false => GrantAction::Revoke,
                },
            };
            let each = objects.iter().flat_map(|object| {
                let known = admin.privileges(session.server(), object.kind).iter();
                let offered = now.offered.iter().filter(|(kind, _)| *kind == object.kind);
                known
                    .map(|name| (*name).to_owned())
                    .chain(offered.flat_map(|(_, names)| names.clone()))
                    .map(|privilege| change(object, privilege))
                    .collect::<Vec<_>>()
            });
            each.collect()
        };
        let apply = |changes: &[GrantChange]| {
            for sql in admin.change_grants(&Grantee::Role(name.into()), changes) {
                run(session, &sql);
            }
        };
        let changes = everything(true);
        apply(&changes);
        let now = grants(session, name);
        for change in &changes {
            let grant = now
                .grants
                .iter()
                .find(|grant| grant.object == change.object);
            let grant = grant.unwrap_or_else(|| panic!("{:?}", change.object));
            let has_it = grant
                .privileges
                .iter()
                .any(|(name, _)| *name == change.privilege);
            assert!(has_it, "{change:?} in {grant:?}");
        }
        // The name of a database is not a pattern unless somebody says so.
        apply(&everything(false));
        let now = grants(session, name);
        assert!(
            now.grants.iter().all(|grant| grant.privileges.is_empty()),
            "{now:?}"
        );
        let columns = block_on(admin.grantable(session, GrantKind::Column)).unwrap();
        let column = columns.into_iter().find(|it| it.title() == "gr_a_b.t.a b");
        let column = column.unwrap();
        let change = |action| GrantChange {
            object: column.clone(),
            privilege: "UPDATE".into(),
            action,
        };
        apply(&[change(GrantAction::Grant)]);
        let now = grants(session, name);
        assert_eq!(granted(&now, "gr_a_b.t.a b").as_deref(), Some("update"));
        apply(&[change(GrantAction::Revoke)]);
        assert_eq!(granted(&grants(session, name), "gr_a_b.t.a b"), None);
        let schema = GrantObject {
            kind: GrantKind::Schema,
            name: ObjectName::new("", "gr_a_b"),
            detail: None,
        };
        apply(&[GrantChange {
            object: schema,
            privilege: "SELECT".into(),
            action: GrantAction::Grant,
        }]);
        let own = server.session_as("gr_user");
        assert!(fetch(&own, "use gr_a_b").is_ok());
        assert!(fetch(&own, "use grxaxb").is_err());
        run(session, "grant insert on `gr_a_b`.* to gr_user");
        let now = grants(session, name);
        assert_eq!(granted(&now, "gr_a_b").as_deref(), Some("select"));
        assert_eq!(
            granted(&now, "gr_a_b (a pattern)").as_deref(),
            Some("insert")
        );
        clean_up(session, &["gr_user"]);
        run(session, "drop database gr_a_b; drop database grxaxb");
    });
}

/// All privileges and the grant option in one statement would take those on
/// databases and tables away from an account of MySQL as well.
#[test]
fn taking_everything_everywhere_leaves_the_rest() {
    on_each(|server, session| {
        clean_up(session, &["ev_all"]);
        database(session, "evalldb");
        run(
            session,
            "create user ev_all; grant select on evalldb.* to ev_all",
        );
        let admin = admin(session);
        let object = grants(session, "ev_all@%").grants.remove(0).object;
        assert_eq!(object.kind, GrantKind::Everywhere);
        for action in [GrantAction::Grant, GrantAction::Revoke] {
            let names = admin.privileges(session.server(), object.kind).iter();
            let changes = names.map(|name| GrantChange {
                object: object.clone(),
                privilege: (*name).into(),
                action,
            });
            let changes: Vec<_> = changes.collect();
            for sql in admin.change_grants(&Grantee::Role("ev_all@%".into()), &changes) {
                run(session, &sql);
            }
        }
        let left = grants(session, "ev_all@%");
        assert_eq!(granted(&left, "every database").as_deref(), Some(""));
        let schema = granted(&left, "evalldb");
        assert_eq!(
            schema.as_deref(),
            Some("select"),
            "maria: {}",
            server.is_maria
        );
        clean_up(session, &["ev_all"]);
        run(session, "drop database evalldb");
    });
}

#[test]
fn everyone_and_what_runs_as_somebody() {
    on_each(|server, session| {
        database(session, "ev_db");
        run(session, "create table t (a int)");
        clean_up(session, &["ev_user"]);
        run(session, "create user ev_user");
        let admin = admin(session);
        assert_eq!(
            admin.terms(session.server()).roles.has_everyone,
            server.is_maria
        );
        if server.is_maria {
            let read = || block_on(admin.grants(session, &Grantee::Everyone)).unwrap();
            assert_eq!(granted(&read(), "ev_db.t"), None);
            run(session, "grant select on ev_db.t to public");
            assert_eq!(granted(&read(), "ev_db.t").as_deref(), Some("select"));
            run(session, "revoke select on ev_db.t from public");
            assert!(
                !self::read(session)
                    .roles
                    .iter()
                    .any(|role| role.name == "PUBLIC")
            );
        }
        let ties = || block_on(admin.role_ties(session, "ev_user@%")).unwrap();
        assert!(ties().is_empty());
        run(
            session,
            "create definer = ev_user@'%' view v as select * from t;
             create definer = ev_user@'%' procedure p() select 1;
             create definer = ev_user@'%' trigger r before insert on t for each row set @a = 1;
             create definer = ev_user@'%' event e on schedule every 1 day disable do select 1",
        );
        let ties = ties();
        assert_eq!(ties.len(), 1);
        assert_eq!(
            (ties[0].database.as_deref(), ties[0].owns),
            (Some("ev_db"), 4)
        );
        run(session, "drop database ev_db; drop user ev_user");
    });
}
