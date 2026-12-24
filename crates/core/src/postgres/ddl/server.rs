//! What doesn't belong to a schema, and the schemas themselves.

use super::{Stage, Writer, foreign_options, id, literal, objects::settings};
use crate::catalog::*;

impl<'a> Writer<'a> {
    pub(super) fn schema(&mut self, schema: &Schema) {
        self.object = ObjectRef::schema(schema.name.clone());
        let name = id(&schema.name);
        // Every new database has this one.
        let condition = match schema.name.as_str() {
            "public" => "IF NOT EXISTS ",
            _ => "",
        };
        self.write(Stage::Before, format!("CREATE SCHEMA {condition}{name}"));
        let target = format!("SCHEMA {name}");
        self.owner(Stage::Before, &target, &schema.owner);
        self.privileges(Stage::Before, &target, &schema.privileges);
        self.comment(Stage::Before, &target, schema.comment.as_deref());
        if !self.options.privileges {
            return;
        }
        for default in &schema.default_privileges {
            let role = id(&default.role);
            let before = self.steps.len();
            self.privileges(Stage::Last, &default.objects, &default.privileges);
            for (_, step) in &mut self.steps[before..] {
                // The kind of object stands alone here.
                step.step.sql = format!(
                    "ALTER DEFAULT PRIVILEGES FOR ROLE {role} IN SCHEMA {name} {}",
                    step.step.sql
                );
            }
        }
    }

    pub(super) fn server_object(
        &mut self,
        server: &ServerObjects,
        object: &ObjectRef,
    ) -> Option<()> {
        let name = &object.name.name;
        match object.kind {
            ObjectKind::Extension => {
                self.extension(server.extensions.iter().find(|e| e.name == *name)?);
            }
            ObjectKind::Role => self.role(server.roles.iter().find(|role| role.name == *name)?),
            ObjectKind::Database => {
                self.database(server.databases.iter().find(|db| db.name == *name)?);
            }
            ObjectKind::ForeignServer => {
                let mut servers = server.foreign_servers.iter();
                self.foreign_server(servers.find(|server| server.name == *name)?);
            }
            ObjectKind::Publication => {
                self.publication(server.publications.iter().find(|p| p.name == *name)?);
            }
            _ => return None,
        }
        Some(())
    }

    pub(super) fn extension(&mut self, extension: &Extension) {
        self.object = ObjectRef::server(ObjectKind::Extension, extension.name.clone());
        let (name, schema) = (id(&extension.name), id(&extension.schema));
        self.write(
            Stage::Before,
            format!("CREATE EXTENSION IF NOT EXISTS {name} WITH SCHEMA {schema}"),
        );
        self.comment(
            Stage::Comments,
            &format!("EXTENSION {name}"),
            extension.comment.as_deref(),
        );
    }

    fn role(&mut self, role: &Role) {
        self.object = ObjectRef::server(ObjectKind::Role, role.name.clone());
        let name = id(&role.name);
        let mut words = Vec::new();
        for (on, word) in [
            (role.can_login, "LOGIN"),
            (role.superuser, "SUPERUSER"),
            (role.create_databases, "CREATEDB"),
            (role.create_roles, "CREATEROLE"),
            (!role.inherits, "NOINHERIT"),
            (role.replication, "REPLICATION"),
            (role.bypasses_policies, "BYPASSRLS"),
        ] {
            if on {
                words.push(word.to_owned());
            }
        }
        if let Some(limit) = role.connection_limit {
            words.push(format!("CONNECTION LIMIT {limit}"));
        }
        if let Some(until) = &role.valid_until {
            words.push(format!("VALID UNTIL {}", literal(until)));
        }
        let words = match words.is_empty() {
            true => String::new(),
            false => format!(" WITH {}", words.join(" ")),
        };
        self.write(Stage::Create, format!("CREATE ROLE {name}{words}"));
        for membership in &role.memberships {
            let mut options = Vec::new();
            if membership.admin {
                options.push("ADMIN OPTION");
            }
            if membership.inherit == Some(!role.inherits) {
                options.push(match role.inherits {
                    true => "INHERIT FALSE",
                    false => "INHERIT TRUE",
                });
            }
            if membership.set == Some(false) {
                options.push("SET FALSE");
            }
            let options = match options.is_empty() {
                true => String::new(),
                false => format!(" WITH {}", options.join(", ")),
            };
            let group = id(&membership.role);
            self.write(Stage::Create, format!("GRANT {group} TO {name}{options}"));
        }
        for setting in settings(&role.settings) {
            self.write(Stage::Create, format!("ALTER ROLE {name} SET {setting}"));
        }
        self.comment(
            Stage::Create,
            &format!("ROLE {name}"),
            role.comment.as_deref(),
        );
    }

    fn database(&mut self, database: &Database) {
        self.object = ObjectRef::server(ObjectKind::Database, database.name.clone());
        let name = id(&database.name);
        // Only this template allows for another encoding or locale.
        let mut lines = vec!["TEMPLATE = template0".to_owned()];
        if self.options.owners {
            lines.push(format!("OWNER = {}", id(&database.owner)));
        }
        lines.push(format!("ENCODING = {}", literal(&database.encoding)));
        for (option, value) in &database.locale {
            let value = match option.as_str() {
                "LOCALE_PROVIDER" => value.clone(),
                _ => literal(value),
            };
            lines.push(format!("{option} = {value}"));
        }
        if let Some(tablespace) = &database.tablespace {
            lines.push(format!("TABLESPACE = {}", id(tablespace)));
        }
        if let Some(limit) = database.connection_limit {
            lines.push(format!("CONNECTION LIMIT = {limit}"));
        }
        let lines = lines.join("\n    ");
        self.write(
            Stage::Create,
            format!("CREATE DATABASE {name} WITH\n    {lines}"),
        );
        for setting in settings(&database.settings) {
            self.write(
                Stage::Create,
                format!("ALTER DATABASE {name} SET {setting}"),
            );
        }
        let target = format!("DATABASE {name}");
        self.privileges(Stage::Create, &target, &database.privileges);
        self.comment(Stage::Create, &target, database.comment.as_deref());
    }

    pub(super) fn foreign_server(&mut self, server: &ForeignServer) {
        self.object = ObjectRef::server(ObjectKind::ForeignServer, server.name.clone());
        let name = id(&server.name);
        let mut sql = format!("CREATE SERVER {name}");
        if let Some(server_type) = &server.server_type {
            sql += &format!(" TYPE {}", literal(server_type));
        }
        if let Some(version) = &server.version {
            sql += &format!(" VERSION {}", literal(version));
        }
        sql += &format!(" FOREIGN DATA WRAPPER {}", id(&server.wrapper));
        sql += &foreign_options(&server.options);
        self.write(Stage::Before, sql);
        self.owner(Stage::Before, &format!("SERVER {name}"), &server.owner);
        let target = format!("FOREIGN SERVER {name}");
        self.privileges(Stage::Before, &target, &server.privileges);
        self.comment(
            Stage::Comments,
            &format!("SERVER {name}"),
            server.comment.as_deref(),
        );
    }

    pub(super) fn publication(&mut self, publication: &Publication) {
        self.object = ObjectRef::server(ObjectKind::Publication, publication.name.clone());
        let name = id(&publication.name);
        let mut sql = format!("CREATE PUBLICATION {name}");
        if publication.all_tables {
            sql += " FOR ALL TABLES";
        } else if !publication.contents.is_empty() {
            // Before 15, the word may only stand once.
            let mut in_tables = false;
            let contents = publication.contents.iter().map(|item| {
                let table = item.strip_prefix("TABLE ");
                let again = std::mem::replace(&mut in_tables, table.is_some());
                table.filter(|_| again).unwrap_or(item)
            });
            sql += &format!(" FOR {}", contents.collect::<Vec<_>>().join(", "));
        }
        let mut options = Vec::new();
        if publication.operations.len() < 4 {
            options.push(format!(
                "publish = {}",
                literal(&publication.operations.join(", "))
            ));
        }
        if publication.via_root {
            options.push("publish_via_partition_root = true".to_owned());
        }
        if !options.is_empty() {
            sql += &format!(" WITH ({})", options.join(", "));
        }
        self.write(Stage::Last, sql);
        let target = format!("PUBLICATION {name}");
        self.owner(Stage::Last, &target, &publication.owner);
        self.comment(Stage::Last, &target, publication.comment.as_deref());
    }
}
