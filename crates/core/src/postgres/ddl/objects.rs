//! Sequences, types, and routines.

use super::{Stage, Writer, id, literal, qualified, relation::literals, routine_word};
use crate::catalog::*;

/// What `CREATE SEQUENCE` has to say because it isn't usual.
pub(super) fn sequence_options(sequence: &Sequence) -> Vec<String> {
    let (lowest, highest) = match sequence.type_name.as_str() {
        "smallint" => (i64::from(i16::MIN), i64::from(i16::MAX)),
        "integer" => (i64::from(i32::MIN), i64::from(i32::MAX)),
        _ => (i64::MIN, i64::MAX),
    };
    let up = sequence.increment > 0;
    let (min, max) = if up { (1, highest) } else { (lowest, -1) };
    let start = if up { sequence.min } else { sequence.max };
    let mut options = Vec::new();
    let mut add = |word: &str, value: i64, usual: i64| {
        if value != usual {
            options.push(format!("{word} {value}"));
        }
    };
    add("INCREMENT BY", sequence.increment, 1);
    add("MINVALUE", sequence.min, min);
    add("MAXVALUE", sequence.max, max);
    add("START WITH", sequence.start, start);
    add("CACHE", sequence.cache, 1);
    if sequence.cycles {
        options.push("CYCLE".to_owned());
    }
    options
}

impl<'a> Writer<'a> {
    pub(super) fn sequence(&mut self, schema: &'a Schema, sequence: &Sequence) {
        if self.belongs_to_serial(schema, sequence) {
            return;
        }
        let name = ObjectName::new(schema.name.clone(), sequence.name.clone());
        self.object = ObjectRef::new(ObjectKind::Sequence, name.clone());
        let name = qualified(&name);
        let unlogged = if sequence.unlogged { "UNLOGGED " } else { "" };
        let mut sql = format!("CREATE {unlogged}SEQUENCE {name}");
        if sequence.type_name != "bigint" {
            sql += &format!(" AS {}", sequence.type_name);
        }
        for option in sequence_options(sequence) {
            sql += &format!("\n    {option}");
        }
        self.write(Stage::Create, sql);
        let target = format!("SEQUENCE {name}");
        self.owner(Stage::Create, &target, &sequence.owner);
        self.privileges(Stage::Create, &target, &sequence.privileges);
        self.comment(Stage::Comments, &target, sequence.comment.as_deref());
    }

    /// The table a sequence belongs to is made after it.
    pub(super) fn sequence_owner(&mut self, schema: &'a Schema, sequence: &Sequence) {
        let Some((table, column)) = &sequence.owned_by else {
            return;
        };
        if sequence.identity || self.belongs_to_serial(schema, sequence) {
            return;
        }
        let name = ObjectName::new(schema.name.clone(), sequence.name.clone());
        self.object = ObjectRef::new(ObjectKind::Sequence, name.clone());
        self.write(
            Stage::Complete,
            format!(
                "ALTER SEQUENCE {} OWNED BY {}.{}",
                qualified(&name),
                qualified(table),
                id(column)
            ),
        );
    }

    pub(super) fn belongs_to_serial(&self, schema: &Schema, sequence: &Sequence) -> bool {
        let serial = sequence.owned_by.as_ref().and_then(|(table, column)| {
            let relation = schema.relation(&table.name)?;
            self.serial(schema, relation, relation.column(column)?)
        });
        serial.is_some()
    }

    /// What the declaration of an identity column can't say about its
    /// sequence.
    pub(super) fn identity_sequence(
        &mut self,
        schema: &Schema,
        relation: &Relation,
        sequence: &Sequence,
    ) {
        let name = ObjectName::new(schema.name.clone(), sequence.name.clone());
        let target = format!("SEQUENCE {}", qualified(&name));
        if sequence.unlogged != relation.unlogged {
            let word = if sequence.unlogged {
                "UNLOGGED"
            } else {
                "LOGGED"
            };
            self.write(Stage::Create, format!("ALTER {target} SET {word}"));
        }
        self.privileges(Stage::Complete, &target, &sequence.privileges);
        self.comment(Stage::Comments, &target, sequence.comment.as_deref());
    }

    pub(super) fn data_type(&mut self, schema: &'a Schema, data_type: &DataType) {
        let name = ObjectName::new(schema.name.clone(), data_type.name.clone());
        self.object = ObjectRef::new(ObjectKind::Type(data_type.kind), name.clone());
        let name = qualified(&name);
        let list = |items: Vec<String>| match items.is_empty() {
            true => "()".to_owned(),
            false => format!("(\n    {}\n)", items.join(",\n    ")),
        };
        let sql = match data_type.kind {
            DataTypeKind::Enum => {
                let labels = list(literals(&data_type.labels));
                format!("CREATE TYPE {name} AS ENUM {labels}")
            }
            DataTypeKind::Composite => {
                let fields = data_type.fields.iter().map(|field| {
                    let collation = field.collation.as_ref();
                    let collation = collation.map(|name| format!(" COLLATE {name}"));
                    let collation = collation.unwrap_or_default();
                    format!("{} {}{collation}", id(&field.name), field.type_name)
                });
                format!("CREATE TYPE {name} AS {}", list(fields.collect()))
            }
            DataTypeKind::Domain => domain(&name, data_type.domain.as_ref()),
            DataTypeKind::Range => {
                format!(
                    "CREATE TYPE {name} AS RANGE {}",
                    list(data_type.parts.clone())
                )
            }
            DataTypeKind::Base => format!("CREATE TYPE {name} {}", list(data_type.parts.clone())),
        };
        if data_type.kind == DataTypeKind::Base {
            // Its functions need the name, and it needs its functions.
            self.write(Stage::Before, format!("CREATE TYPE {name}"));
        }
        self.create_object(Stage::Create, sql);
        let target = match data_type.kind {
            DataTypeKind::Domain => format!("DOMAIN {name}"),
            _ => format!("TYPE {name}"),
        };
        self.owner(Stage::Create, &target, &data_type.owner);
        self.privileges(
            Stage::Create,
            &format!("TYPE {name}"),
            &data_type.privileges,
        );
        self.comment(Stage::Comments, &target, data_type.comment.as_deref());
        for field in &data_type.fields {
            let target = format!("COLUMN {name}.{}", id(&field.name));
            self.comment(Stage::Comments, &target, field.comment.as_deref());
        }
    }

    pub(super) fn routine(&mut self, schema: &'a Schema, routine: &Routine) {
        let name = ObjectName::new(schema.name.clone(), routine.name.clone());
        let object = ObjectRef::new(ObjectKind::Routine(routine.kind), name.clone());
        self.object = object.with_detail(routine.signature.clone());
        let definition = routine.definition.as_deref().unwrap_or_default();
        if !definition.is_empty() {
            self.create_object(Stage::Create, definition.trim_end().to_owned());
        }
        let word = routine_word(routine.kind);
        let target = format!("{word} {}({})", qualified(&name), routine.signature);
        self.owner(Stage::Create, &target, &routine.owner);
        self.privileges(Stage::Create, &target, &routine.privileges);
        self.comment(Stage::Comments, &target, routine.comment.as_deref());
    }
}

fn domain(name: &str, domain: Option<&Domain>) -> String {
    let Some(domain) = domain else {
        return format!("CREATE DOMAIN {name}");
    };
    let mut sql = format!("CREATE DOMAIN {name} AS {}", domain.base_type);
    if let Some(collation) = &domain.collation {
        sql += &format!(" COLLATE {collation}");
    }
    if let Some(default) = &domain.default {
        sql += &format!(" DEFAULT {default}");
    }
    if !domain.nullable {
        sql += " NOT NULL";
    }
    for (check, definition) in &domain.checks {
        sql += &format!("\n    {}", super::relation::named(check, definition));
    }
    sql
}

/// Settings of a role or database, each as `name TO value`.
pub(super) fn settings(settings: &[String]) -> Vec<String> {
    /// The server keeps the lists in these the way they are written in SQL.
    const LISTS: [&str; 6] = [
        "local_preload_libraries",
        "search_path",
        "session_preload_libraries",
        "shared_preload_libraries",
        "temp_tablespaces",
        "unix_socket_directories",
    ];
    let settings = settings.iter().filter_map(|setting| {
        let (name, value) = setting.split_once('=')?;
        let value = match LISTS.contains(&name.to_ascii_lowercase().as_str()) {
            // An empty name in quotes isn't allowed, an empty text is.
            true if !value.is_empty() => value.replace("\"\"", "''"),
            _ => literal(value),
        };
        let name: Vec<_> = name.split('.').map(id).collect();
        Some(format!("{} TO {value}", name.join(".")))
    });
    settings.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences_only_say_what_is_unusual() {
        let mut sequence = Sequence {
            type_name: "integer".into(),
            start: 1,
            min: 1,
            max: i64::from(i32::MAX),
            increment: 1,
            cache: 1,
            ..Sequence::default()
        };
        assert!(sequence_options(&sequence).is_empty());
        sequence.start = 5;
        sequence.cycles = true;
        assert_eq!(sequence_options(&sequence), ["START WITH 5", "CYCLE"]);
        let down = Sequence {
            type_name: "bigint".into(),
            start: -1,
            min: i64::MIN,
            max: -1,
            increment: -2,
            cache: 1,
            ..Sequence::default()
        };
        assert_eq!(sequence_options(&down), ["INCREMENT BY -2"]);
    }

    #[test]
    fn settings_keep_lists_as_they_are() {
        let list = [
            "search_path=\"$user\", public",
            "work_mem=64MB",
            "app.who=it's",
            "search_path=\"\"",
        ];
        assert_eq!(
            settings(&list.map(str::to_owned)),
            [
                "search_path TO \"$user\", public",
                "work_mem TO '64MB'",
                "app.who TO 'it''s'",
                "search_path TO ''",
            ]
        );
    }
}
