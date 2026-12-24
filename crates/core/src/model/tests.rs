use super::*;
use crate::diagram::Point;

fn name(table: &str) -> ObjectName {
    ObjectName::new("shop", table)
}

/// All whose tables can be changed.
fn drivers() -> Vec<&'static str> {
    let all = driver::ALL.iter();
    let can = |ddl: &dyn DdlWriter| ddl.can_alter();
    all.filter(|driver| driver.dialect().ddl().is_some_and(can))
        .map(|driver| driver.id())
        .collect()
}

/// Customers with orders, made the way somebody would do it.
fn shop(driver: &str) -> Model {
    let mut model = Model::new(driver, "shop");
    for table in ["customers", "orders"] {
        let mut design = model.draft("shop");
        design.name.name = table.into();
        model = model.changed(None, &design).unwrap();
    }
    model
        .relate((&name("orders"), None), (&name("customers"), None))
        .unwrap();
    model
}

#[test]
fn a_file_comes_back_as_it_was() {
    for driver in drivers() {
        let mut model = shop(driver);
        model
            .look
            .spots_mut()
            .insert(name("orders"), Point::new(10., 20.));
        model.look.colors.insert(name("orders"), 2);
        let text = model.to_text();
        let back = Model::from_text(&text).unwrap();
        assert_eq!(back, model, "{text}");
        assert_eq!(back.to_text(), text);
        assert!(!text.contains("definition"), "{text}");
        let of_column: Vec<_> = text
            .lines()
            .filter(|line| line.contains("customer_id") && line.contains("\"type\""))
            .collect();
        assert_eq!(of_column.len(), 1, "{text}");
        assert_eq!(model.problems(), Vec::<String>::new());
    }
}

#[test]
fn a_change_touches_only_its_lines() {
    let model = shop("postgres");
    let mut design = model.design(&name("customers")).unwrap();
    design.add_column(usize::MAX);
    design.names[1] = "email".into();
    design.table.columns[1].type_name = "text".into();
    let changed = model.changed(Some(&name("customers")), &design).unwrap();
    let (before, after) = (model.to_text(), changed.to_text());
    let new: Vec<_> = after
        .lines()
        .filter(|line| !before.lines().any(|old| old == *line))
        .collect();
    // The line before the new one gets a comma.
    assert!(new.len() <= 2, "{new:?}");
}

#[test]
fn what_is_no_model_says_so() {
    for text in [
        "",
        "{}",
        "[1]",
        "select 1",
        r#"{"format":"otterbase-model"}"#,
    ] {
        assert!(Model::from_text(text).is_err(), "{text}");
    }
    let newer = r#"{"format":"otterbase-model","version":99,"driver":"postgres"}"#;
    assert!(Model::from_text(newer).unwrap_err().contains("newer"));
    let other = r#"{"format":"otterbase-model","version":1,"driver":"dbase"}"#;
    assert!(Model::from_text(other).unwrap_err().contains("dbase"));
    let twice = shop("postgres")
        .to_text()
        .replace("\"customers\"", "\"orders\"");
    assert!(Model::from_text(&twice).unwrap_err().contains("twice"));
}

#[test]
fn names_follow() {
    let mut model = shop("postgres");
    model.look.colors.insert(name("customers"), 4);
    let mut design = model.design(&name("customers")).unwrap();
    design.name.name = "people".into();
    design.names[0] = "number".into();
    let model = model.changed(Some(&name("customers")), &design).unwrap();
    let key = &model
        .catalog
        .relation(&name("orders"))
        .unwrap()
        .foreign_keys[0];
    assert_eq!(key.references, name("people"));
    assert_eq!(key.referenced_columns, ["number"]);
    assert_eq!(model.look.colors[&name("people")], 4);
    assert_eq!(model.renames.objects.len(), 1);
    assert_eq!(model.renames.columns.len(), 1);

    // A second time, it is still known by its first name.
    let mut design = model.design(&name("people")).unwrap();
    design.name.name = "persons".into();
    design.names[0] = "no".into();
    let model = model.changed(Some(&name("people")), &design).unwrap();
    assert_eq!(model.renames.objects[0].0.name, name("customers"));
    assert_eq!(model.renames.objects[0].1, name("persons"));
    assert_eq!(
        model.renames.columns,
        [(name("customers"), "id".into(), "no".into())]
    );

    // Back to where it started, nothing has another name.
    let mut design = model.design(&name("persons")).unwrap();
    design.name.name = "customers".into();
    design.names[0] = "id".into();
    let model = model.changed(Some(&name("persons")), &design).unwrap();
    assert!(model.renames.is_empty(), "{:?}", model.renames);
}

#[test]
fn a_table_goes_with_what_refers_to_it() {
    let mut model = shop("postgres");
    model.look.colors.insert(name("customers"), 4);
    model.remove(&[name("customers")].into());
    let orders = model.catalog.relation(&name("orders")).unwrap();
    assert!(orders.foreign_keys.is_empty());
    assert!(orders.column("customer_id").is_some());
    assert!(model.look.colors.is_empty());
}

#[test]
fn relations_need_a_key() {
    let mut model = shop("postgres");
    let (orders, customers) = (name("orders"), name("customers"));
    let again = model.relate((&orders, Some("customer_id")), (&customers, Some("id")));
    assert!(again.unwrap_err().contains("already"));
    let wrong = model.relate((&customers, Some("id")), (&orders, Some("customer_id")));
    assert!(wrong.unwrap_err().contains("isn't one"));
    // Another one to the same table gets a column of its own.
    model.relate((&orders, None), (&customers, None)).unwrap();
    let table = model.catalog.relation(&orders).unwrap();
    assert!(table.column("customer_id_2").is_some());
    let key = table.foreign_keys[1].clone();
    model.unrelate(&orders, &key);
    let table = model.catalog.relation(&orders).unwrap();
    assert_eq!(table.foreign_keys.len(), 1);
    // To itself, too.
    model.relate((&orders, None), (&orders, None)).unwrap();
    let table = model.catalog.relation(&orders).unwrap();
    assert!(table.column("order_id").is_some());
}

#[test]
fn a_script_has_everything() {
    for driver in drivers() {
        let script = shop(driver).script().unwrap().to_string();
        assert!(script.contains("customer_id"), "{script}");
        assert!(script.contains("FOREIGN KEY"), "{script}");
        assert!(script.contains("PRIMARY KEY"), "{script}");
    }
}

#[test]
fn a_table_that_exists_is_no_name_for_a_new_one() {
    let model = shop("postgres");
    let mut design = model.draft("shop");
    design.name.name = "orders".into();
    assert!(model.changed(None, &design).is_err());
}

#[test]
fn the_usual_schema_is_there_already() {
    let mut model = Model::new("postgres", "public");
    let design = model.draft("public");
    model = model.changed(None, &design).unwrap();
    let script = model.script().unwrap().to_string();
    assert!(script.contains("SCHEMA IF NOT EXISTS public"), "{script}");
}
