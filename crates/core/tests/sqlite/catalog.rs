//! What is there, where it is used, and how much space it takes.

use otterbase_core::catalog::*;

use crate::{File, one, setup};

const SCHEMA: &str = "
create table customers (id integer primary key, name text unique, story text,
    short text as (substr(name, 1, 3)), check (length(name) > 0));
create index by_story on customers (lower(story));
create table orders (id integer primary key, customer integer references customers (id));
create view names as select name from customers;
create view more as
select name
from names; -- customers
create trigger touch after insert on orders begin
    update customers
    set name = name where id = new.customer;
end;
create table pairs (a text, b text, primary key (a, b)) without rowid;
create virtual table words using fts5(word);
";

fn table(name: &str) -> ObjectRef {
    let kind = ObjectKind::Relation(RelationKind::Table);
    ObjectRef::new(kind, ObjectName::new("main", name))
}

#[test]
fn finds_usages() {
    let file = File::new(SCHEMA);
    let find = |object: &ObjectRef| -> Vec<String> {
        let usages = file.connection.usages(object).recv_blocking().unwrap();
        let usages = usages.unwrap().into_iter().map(|usage| {
            let detail = usage.object.detail.unwrap_or_default();
            let name = format!("{} {}", usage.object.name.name, detail);
            match usage.evidence {
                Evidence::Dependency => name.trim().to_owned(),
                Evidence::Text { line, .. } => format!("{} line {line}", name.trim()),
            }
        });
        usages.collect()
    };
    assert_eq!(
        find(&table("customers")),
        [
            "names",
            "orders foreign key customer",
            "orders touch line 2"
        ]
    );
    assert_eq!(find(&table("names")), ["more"]);
    let column =
        |name: &str| ObjectRef::new(ObjectKind::Column, table("customers").name).with_detail(name);
    assert_eq!(
        find(&column("name")),
        [
            "customers check",
            "customers unique name",
            "customers short",
            "names line 1",
            "orders touch line 3",
        ]
    );
    assert_eq!(find(&column("story")), ["customers by_story"]);
}

#[test]
fn knows_how_large_tables_are() {
    let file = File::new(SCHEMA);
    let session = file.session();
    setup(
        &session,
        "insert into customers (name, story)
            with recursive n(x) as (select 1 union all select x + 1 from n where x < 5000)
            select 'name ' || x, hex(randomblob(20)) from n",
    );
    setup(&session, "insert into pairs select name, id from customers");
    setup(&session, "insert into words select story from customers");
    let sizes = |only| {
        file.connection
            .sizes("main", only)
            .recv_blocking()
            .unwrap()
            .unwrap()
    };
    let all = sizes(None);
    let names: Vec<_> = all.iter().map(|size| size.name.as_str()).collect();
    assert_eq!(names, ["customers", "orders", "pairs", "words"]);
    assert_eq!(all[0].estimated_rows, Some(5000));
    assert_eq!(all[0].index_sizes.len(), 2);
    assert_eq!(all[2].estimated_rows, Some(5000));
    assert!(
        all[3].table > 100_000 && all[3].estimated_rows.is_none(),
        "{all:?}"
    );
    let sum: u64 = all.iter().map(RelationSize::total).sum();
    let file_size: u64 = one(
        &session,
        "select page_count * page_size from pragma_page_count, pragma_page_size",
    )
    .parse()
    .unwrap();
    // The rest is the list of all tables, and what nobody uses.
    assert!(
        sum < file_size && file_size - sum < 3 * 4096,
        "{sum} of {file_size}"
    );
    assert_eq!(sizes(Some("customers")), all[..1]);
}
