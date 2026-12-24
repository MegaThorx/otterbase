//! Two databases on a server, to turn one into the other.

use otterbase_core::{
    Connection, Core, Session,
    catalog::*,
    ddl::{Change, ChangeOptions, Plan, Renames},
};

use super::{
    catalogs::{comparable, everything, writer},
    fetch, open_url, run,
};

pub struct Server {
    pub core: Core,
    pub admin: Connection,
    pub major: u32,
    names: [String; 2],
    pub databases: Vec<(Connection, Session)>,
}

impl Server {
    pub fn new(url: &str, prefix: &str) -> Self {
        let (core, admin) = open_url(url, |_| {});
        // Others may run the same tests on the same servers.
        let run_id = std::process::id();
        let names = ["a", "b"].map(|end| format!("otterbase_{prefix}_{run_id}_{end}"));
        let mut databases = Vec::new();
        for name in &names {
            let sql = format!("drop database if exists {name} with (force)");
            run(admin.metadata(), &sql);
            let sql = format!("create database {name} template template0");
            run(admin.metadata(), &sql);
            let mut profile = admin.profile().clone();
            profile.params.database.clone_from(name);
            let (_, credentials) = otterbase_core::parse_url(url).unwrap();
            let connection = core.open(&profile, credentials);
            let connection = connection.recv_blocking().unwrap().unwrap();
            let session = connection.open_session().recv_blocking().unwrap().unwrap();
            run(&session, "set client_min_messages = warning");
            databases.push((connection, session));
        }
        Self {
            major: admin.server().major,
            core,
            admin,
            names,
            databases,
        }
    }

    /// Empties a database and runs a script in it.
    pub fn fill(&self, which: usize, sql: &str) -> Result<(), String> {
        let (_, session) = &self.databases[which];
        run(
            session,
            "do $$ declare s name; begin
               for s in select nspname from pg_namespace
                        where nspname !~ '^pg_' and nspname <> 'information_schema' loop
                 execute format('drop schema %I cascade', s);
               end loop;
               for s in select pubname from pg_publication loop
                 execute format('drop publication %I', s);
               end loop;
             end $$; create schema public",
        );
        fetch(session, sql).map_err(|error| format!("{error}\n{sql}"))?;
        Ok(())
    }

    pub fn read(&self, which: usize) -> Catalog {
        everything(&self.databases[which].0)
    }

    pub fn plan(&self, from: &Catalog, to: &Catalog, renames: &Renames) -> Plan {
        let options = ChangeOptions {
            major: self.major,
            ..ChangeOptions::default()
        };
        self.plan_with(from, to, renames, &options)
    }

    pub fn plan_with(
        &self,
        from: &Catalog,
        to: &Catalog,
        renames: &Renames,
        options: &ChangeOptions,
    ) -> Plan {
        writer(&self.admin)
            .alter(Change {
                from,
                to,
                renames,
                options,
            })
            .unwrap()
    }

    /// Runs a plan the way it is meant to.
    pub fn play(&self, which: usize, plan: &Plan) -> Result<(), String> {
        let (_, session) = &self.databases[which];
        for group in plan.transactions() {
            let steps = &plan.steps[group];
            let alone = steps.iter().any(|step| step.alone);
            if !alone {
                run(session, "begin");
            }
            for step in steps {
                if let Err(error) = fetch(session, &step.step.sql) {
                    let _ = fetch(session, "rollback");
                    return Err(format!("{error}\n{}", step.step.sql));
                }
            }
            if !alone {
                run(session, "commit");
            }
        }
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.databases.clear();
        for name in &self.names {
            let sql = format!("drop database if exists {name} with (force)");
            let _ = fetch(self.admin.metadata(), &sql);
        }
    }
}

/// Without the order of columns, which can't be changed.
pub fn unordered(catalog: &Catalog) -> Catalog {
    let mut schemas = comparable(catalog);
    for schema in &mut schemas {
        for relation in &mut schema.relations {
            if !matches!(
                relation.kind,
                RelationKind::View | RelationKind::MaterializedView
            ) {
                relation.columns.sort_by(|a, b| a.name.cmp(&b.name));
                relation.columns.iter_mut().for_each(|c| c.number = 0);
            }
        }
        for data_type in &mut schema.types {
            data_type.fields.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }
    Catalog {
        schemas: schemas.into_iter().map(Into::into).collect(),
        server: catalog.server.clone(),
    }
}
