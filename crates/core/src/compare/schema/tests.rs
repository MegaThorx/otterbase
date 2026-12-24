use std::sync::Arc;

use super::*;
use crate::driver;

fn column(name: &str, type_name: &str) -> Column {
    Column {
        name: name.into(),
        type_name: type_name.into(),
        nullable: true,
        ..Column::default()
    }
}

fn table(name: &str, columns: &[(&str, &str)]) -> Relation {
    Relation {
        name: name.into(),
        columns: columns
            .iter()
            .map(|(name, kind)| column(name, kind))
            .collect(),
        ..Relation::default()
    }
}

fn view(name: &str, query: &str, needs: &str) -> Relation {
    let table = ObjectName::new("s", needs);
    Relation {
        name: name.into(),
        kind: RelationKind::View,
        definition: Some(query.into()),
        depends_on: vec![ObjectRef::new(
            ObjectKind::Relation(RelationKind::Table),
            table,
        )],
        ..Relation::default()
    }
}

fn catalog(schema: &str, relations: Vec<Relation>) -> Catalog {
    let schema = Schema {
        name: schema.into(),
        loaded: true,
        relations,
        ..Schema::default()
    };
    Catalog {
        schemas: vec![Arc::new(schema)],
        server: None,
    }
}

fn diff(now: Catalog, wanted: Catalog) -> SchemaDiff {
    let pairs = SchemaPair::by_name(&now, &wanted);
    let dialect = driver::by_id("postgres").unwrap().dialect();
    SchemaDiff::new(
        &now,
        &wanted,
        &pairs,
        Options::default(),
        Renames::default(),
        dialect,
        (&Default::default(), &Default::default()),
    )
}

fn states(diff: &SchemaDiff) -> Vec<(String, State)> {
    let items = diff.items().iter();
    let items = items.filter(|item| item.object.kind != ObjectKind::Schema);
    items
        .map(|item| (item.object.name.name.clone(), item.state))
        .collect()
}

fn object(kind: RelationKind, name: &str) -> ObjectRef {
    ObjectRef::new(ObjectKind::Relation(kind), ObjectName::new("s", name))
}

#[test]
fn every_state_is_told_apart() {
    let now = catalog(
        "s",
        vec![
            table("extra", &[("a", "integer")]),
            table("other", &[("a", "integer")]),
            table("same", &[("a", "integer"), ("b", "text")]),
        ],
    );
    let wanted = catalog(
        "s",
        vec![
            table("missing", &[("a", "uuid")]),
            table("other", &[("a", "bigint")]),
            table("same", &[("b", "text"), ("a", "integer")]),
        ],
    );
    let diff = diff(now, wanted);
    let is = |name: &str, state| (name.to_owned(), state);
    assert_eq!(
        states(&diff),
        [
            is("extra", State::Extra),
            is("missing", State::Missing),
            is("other", State::Different),
            is("same", State::Same),
        ]
    );
    let other = diff.item(&object(RelationKind::Table, "other")).unwrap();
    assert_eq!(other.parts.len(), 1);
    assert_eq!(
        (other.parts[0].now.as_str(), other.parts[0].wanted.as_str()),
        ("integer", "bigint")
    );
    // The order of columns doesn't count, but isn't kept quiet.
    assert_eq!(
        diff.item(&object(RelationKind::Table, "same"))
            .unwrap()
            .notes
            .len(),
        1
    );
}

#[test]
fn choosing_draws_in_what_is_needed() {
    let now = catalog(
        "s",
        vec![
            view("old_view", "select gone from s.t", "t"),
            table("t", &[("gone", "text"), ("id", "integer")]),
            table("unrelated", &[("a", "text")]),
        ],
    );
    let wanted = catalog(
        "s",
        vec![
            table("t", &[("id", "integer"), ("fresh", "date")]),
            view("v", "select fresh from s.t", "t"),
        ],
    );
    let diff = diff(now, wanted);
    let chosen = diff.choose(&[object(RelationKind::View, "v")]);
    let names: Vec<_> = chosen
        .objects
        .iter()
        .map(|o| o.name.name.as_str())
        .collect();
    assert_eq!(names, ["t", "old_view", "v"]);
    let reasons: Vec<_> = chosen
        .drawn_in
        .iter()
        .map(|(o, why)| format!("{} {why}", o.name.name))
        .collect();
    assert_eq!(reasons, ["t needed by v", "old_view uses t"]);
    let alone = diff.choose(&[object(RelationKind::Table, "unrelated")]);
    assert_eq!((alone.objects.len(), alone.drawn_in.len()), (1, 0));
    let migration = diff.migrate(&alone, &Default::default()).unwrap();
    assert_eq!(migration.plan.to_string(), "DROP TABLE s.unrelated;\n");
    assert_eq!(migration.lost.len(), 1);
    assert!(
        migration
            .back
            .to_string()
            .starts_with("CREATE TABLE s.unrelated")
    );
}

/// A table that is only here goes when it is drawn in, and its rows with it.
#[test]
fn foreign_keys_only_need_their_own_columns() {
    let key = |columns: &[&str]| Constraint {
        name: "t_pkey".into(),
        kind: ConstraintKind::PrimaryKey,
        columns: columns.iter().map(|&name| name.into()).collect(),
        validated: true,
        ..Constraint::default()
    };
    let t = |columns: &[(&str, &str)], primary: &[&str]| Relation {
        constraints: vec![key(primary)],
        ..table("t", columns)
    };
    let user = Relation {
        foreign_keys: vec![ForeignKey {
            name: "user_t".into(),
            columns: vec!["t_id".into()],
            references: ObjectName::new("s", "t"),
            referenced_columns: vec!["id".into()],
            validated: true,
            ..ForeignKey::default()
        }],
        ..table("user", &[("t_id", "integer")])
    };
    let old = t(&[("id", "integer"), ("city", "text")], &["id"]);
    let drawn = |new: Option<Relation>| {
        let now = catalog("s", vec![old.clone(), user.clone()]);
        let diff = diff(now, catalog("s", new.into_iter().collect()));
        diff.choose(&[object(RelationKind::Table, "t")])
            .drawn_in
            .len()
    };
    assert_eq!(drawn(Some(t(&[("id", "integer")], &["id"]))), 0);
    assert_eq!(
        drawn(Some(t(&[("id", "bigint"), ("city", "text")], &["id"]))),
        1
    );
    assert_eq!(
        drawn(Some(t(&[("id", "integer"), ("city", "text")], &["city"]))),
        1
    );
    assert_eq!(drawn(Some(t(&[("city", "text")], &["city"]))), 1);
    assert_eq!(drawn(None), 1);
}

/// A job does the same again and again, so it comes back after it has worked.
#[test]
fn renames_happen_only_once() {
    let old = [("id", "integer"), ("name", "text")];
    let new = [("id", "integer"), ("title", "text")];
    let of = |name: &str| ObjectName::new("s", name);
    let kind = RelationKind::Table;
    let mut renames = Renames::default();
    for (old, new) in [("a", "b"), ("b", "c")] {
        renames.objects.push((object(kind, old), of(new)));
    }
    renames
        .columns
        .push((of("a"), "name".into(), "title".into()));
    let wanted = || catalog("s", vec![table("b", &new), table("c", &old)]);
    let mut first = diff(
        catalog("s", vec![table("a", &old), table("b", &old)]),
        wanted(),
    );
    first.set_renames(renames.clone());
    assert_eq!(*first.renames(), renames);
    assert!(first.items().iter().all(|item| item.state != State::Extra));

    let mut again = diff(wanted(), wanted());
    again.set_renames(renames);
    assert!(again.renames().is_empty());
    assert!(again.is_same());

    // Nobody can say whether these two have changed places already.
    let mut circle = Renames::default();
    for (old, new) in [("b", "c"), ("c", "b")] {
        circle.objects.push((object(kind, old), of(new)));
    }
    again.set_renames(circle);
    assert!(again.renames().is_empty() && again.is_same());
}

#[test]
fn renames_are_only_suggested() {
    let columns = [
        ("id", "integer"),
        ("name", "text"),
        ("born", "date"),
        ("city", "text"),
    ];
    let mut renamed = columns;
    renamed[3].0 = "home_city";
    let now = catalog("s", vec![table("people", &columns)]);
    let wanted = catalog("s", vec![table("persons", &renamed)]);
    let mut diff = diff(now, wanted);
    assert_eq!(
        states(&diff)
            .iter()
            .filter(|(_, s)| *s == State::Different)
            .count(),
        0
    );
    let found = diff.suggestions();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].to.name, "persons");
    diff.accept(&found[0]);
    let item = diff.item(&object(RelationKind::Table, "persons")).unwrap();
    assert_eq!(
        (item.state, item.was.as_ref().unwrap().name.as_str()),
        (State::Different, "people")
    );
    let found = diff.suggestions();
    assert_eq!(found[0].column, Some(("city".into(), "home_city".into())));
    diff.accept(&found[0]);
    let all = diff.choose(&[object(RelationKind::Table, "persons")]);
    let migration = diff.migrate(&all, &Default::default()).unwrap();
    let script = migration.plan.to_string();
    assert!(
        script.contains("RENAME TO persons") && script.contains("RENAME COLUMN city TO home_city"),
        "{script}"
    );
    assert!(!script.contains("DROP"), "{script}");
    let back = migration.back.to_string();
    assert!(
        back.contains("RENAME TO people") && back.contains("RENAME COLUMN home_city TO city"),
        "{back}"
    );
    diff.reject(&object(RelationKind::Table, "persons"), None);
    assert!(diff.renames().is_empty());
}

#[test]
fn schemas_of_other_names_are_paired() {
    let now = catalog("dev", vec![table("t", &[("a", "integer")])]);
    let mut theirs = table("t", &[("a", "integer")]);
    theirs.foreign_keys.push(ForeignKey {
        name: "k".into(),
        columns: vec!["a".into()],
        references: ObjectName::new("live", "t"),
        referenced_columns: vec!["a".into()],
        definition: "FOREIGN KEY (a) REFERENCES live.t(a)".into(),
        validated: true,
        ..ForeignKey::default()
    });
    let wanted = catalog("live", vec![theirs]);
    for driver in ["postgres", "mysql"] {
        let diff = SchemaDiff::new(
            &now,
            &wanted,
            &[SchemaPair::new("dev", "live")],
            Options::default(),
            Renames::default(),
            driver::by_id(driver).unwrap().dialect(),
            (&Default::default(), &Default::default()),
        );
        let item = diff
            .items()
            .iter()
            .find(|i| i.object.name.name == "t")
            .unwrap();
        assert_eq!(item.state, State::Different, "{driver}");
        assert_eq!(item.parts.len(), 1);
        assert!(item.parts[0].wanted.contains("dev"), "{:?}", item.parts);
    }
}
