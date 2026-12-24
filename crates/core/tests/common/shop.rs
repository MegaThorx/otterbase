//! A small shop to change things in.

use std::sync::Arc;

use otterbase_core::{
    Session,
    catalog::*,
    ddl::{ApplyError, Baseline, ChangeOptions, DdlWriter, Plan, TableDesign, apply},
};

use super::{
    block_on,
    catalogs::{read, writer},
    fetch, own_servers,
    server::Server,
};

pub const SHOP: &str = "
create schema shop;
create schema reports;
create table shop.customers (id int generated always as identity primary key, name text not null);
create table shop.orders (
  id int generated always as identity primary key,
  customer int not null references shop.customers,
  total numeric(10,2) not null default 0,
  note varchar(20),
  created timestamptz not null default now(),
  constraint positive check (total >= 0)
);
create index by_note on shop.orders (lower(note)) where note is not null;
create table shop.lines (order_id int references shop.orders on delete cascade, line int);
create view reports.totals as select customer, sum(total) as total from shop.orders group by customer;
create view reports.big as select * from reports.totals where total > 100;
grant select on reports.totals to pg_monitor;
insert into shop.customers (name) values ('Ada'), ('Bo');
insert into shop.orders (customer, total, note) values (1, 500, 'first'), (2, 3, null);
insert into shop.lines values (1, 1);
";

pub struct Shop<'a> {
    pub server: &'a Server,
    pub ddl: &'static dyn DdlWriter,
}

impl<'a> Shop<'a> {
    pub fn new(server: &'a Server, sql: &str) -> Self {
        server.fill(0, sql).unwrap();
        Self {
            server,
            ddl: writer(&server.admin),
        }
    }

    pub fn session(&self) -> &Session {
        &self.server.databases[0].1
    }

    pub fn what(table: &str) -> Introspect {
        let name = ObjectName::new("shop", table);
        let kind = ObjectKind::Relation(RelationKind::Table);
        Introspect::with_dependents(&ObjectRef::new(kind, name))
    }

    pub fn catalog(&self, table: &str) -> Arc<Catalog> {
        Arc::new(read(&self.server.databases[0].0, Self::what(table)))
    }

    pub fn open(&self, table: &str) -> TableDesign {
        TableDesign::open(self.catalog(table), &ObjectName::new("shop", table)).unwrap()
    }

    pub fn plan(&self, design: &TableDesign) -> Plan {
        assert_eq!(design.problems(self.ddl), []);
        let options = ChangeOptions {
            major: self.server.major,
            ..ChangeOptions::default()
        };
        design.plan(self.ddl, &options).unwrap()
    }

    pub fn apply(&self, design: &TableDesign, plan: Plan) -> Result<(), ApplyError> {
        let baseline = design.baseline.clone().map(|catalog| Baseline {
            what: Self::what(&design.original.name),
            catalog,
        });
        self.run(plan, baseline)
    }

    pub fn run(&self, plan: Plan, baseline: Option<Baseline>) -> Result<(), ApplyError> {
        let work = apply(&self.server.databases[0].0, plan, baseline);
        block_on(work.finish()).map(drop)
    }

    pub fn value(&self, sql: &str) -> String {
        let rows = fetch(self.session(), sql).unwrap();
        let columns = rows.columns().len();
        let rows = rows.iter().map(|row| {
            let cells = (0..columns).map(|ix| row.get(ix).unwrap_or("null"));
            cells.collect::<Vec<_>>().join(",")
        });
        rows.collect::<Vec<_>>().join(";")
    }
}

pub fn on_each(prefix: &str, test: impl Fn(&Server) + Clone + Send + 'static) {
    let threads: Vec<_> = own_servers()
        .into_iter()
        .map(|url| {
            let (test, prefix) = (test.clone(), prefix.to_owned());
            std::thread::spawn(move || test(&Server::new(&url, &prefix)))
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
}
