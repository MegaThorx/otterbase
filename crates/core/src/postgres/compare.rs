use super::PostgresDialect;
use crate::{
    Dialect, TypeCategory,
    catalog::ObjectName,
    compare::{Meaning, RowDialect, Shape},
};

/// `character varying(20)` as its name without the number, and the numbers.
fn parts(type_name: &str) -> (String, Vec<u32>) {
    let Some((before, rest)) = type_name.split_once('(') else {
        return (type_name.to_owned(), Vec::new());
    };
    let (numbers, after) = rest.split_once(')').unwrap_or((rest, ""));
    let numbers = numbers.split(',').filter_map(|n| n.trim().parse().ok());
    (format!("{}{after}", before.trim_end()), numbers.collect())
}

pub(super) struct PostgresRows;

const DIALECT: PostgresDialect = PostgresDialect;

fn whole(bits: u32) -> Shape {
    let end = 1_i128 << (bits - 1);
    Shape::Whole {
        min: -end,
        max: end - 1,
    }
}

impl RowDialect for PostgresRows {
    fn shape(&self, type_name: &str, category: TypeCategory) -> Shape {
        let text = |chars, padded| Shape::Text {
            chars,
            bytes: None,
            padded,
            nul: false,
        };
        let decimal = |size| Shape::Decimal {
            size,
            specials: true,
        };
        let (base, numbers) = parts(type_name);
        let first = numbers.first().copied();
        let length = first.map(u64::from);
        let places = first.unwrap_or(6);
        match base.as_str() {
            "boolean" | "bool" => Shape::Boolean,
            "smallint" | "int2" => whole(16),
            "integer" | "int4" => whole(32),
            "bigint" | "int8" => whole(64),
            "oid" => Shape::Whole {
                min: 0,
                max: u32::MAX.into(),
            },
            "numeric" => match (first, numbers.get(1)) {
                (Some(digits), places) => {
                    let places = places.copied().unwrap_or(0);
                    match digits >= places {
                        true => decimal(Some((digits - places, places))),
                        false => decimal(Some((0, places))),
                    }
                }
                // Also with a negative scale, which few know.
                _ => decimal(None),
            },
            "money" => Shape::Decimal {
                size: Some((17, 2)),
                specials: false,
            },
            "real" | "float4" => Shape::Float {
                single: true,
                specials: true,
            },
            "double precision" | "float8" => Shape::Float {
                single: false,
                specials: true,
            },
            "text" | "citext" => text(None, false),
            "character varying" | "varchar" => text(length, false),
            "character" | "bpchar" | "char" => text(length, true),
            "name" => Shape::Text {
                chars: None,
                bytes: Some(63),
                padded: false,
                nul: false,
            },
            "bytea" => Shape::Bytes {
                max: None,
                fixed: false,
                prefix: "\\x",
            },
            "bit" => Shape::Bits {
                length: Some(length.unwrap_or(1)),
                varying: false,
                number: false,
            },
            "bit varying" | "varbit" => Shape::Bits {
                length,
                varying: true,
                number: false,
            },
            "date" => Shape::Date { lax: false },
            "time without time zone" | "time" => Shape::Time {
                places,
                long: false,
            },
            "timestamp without time zone" | "timestamp" => Shape::Moment {
                zone: false,
                places,
                lax: false,
            },
            "timestamp with time zone" | "timestamptz" => Shape::Moment {
                zone: true,
                places,
                lax: false,
            },
            "json" | "jsonb" => Shape::Json { exact: true },
            "uuid" => Shape::Uuid,
            _ => match category {
                // Domains, mostly.
                TypeCategory::Number => decimal(None),
                TypeCategory::Text | TypeCategory::Enum => text(None, false),
                TypeCategory::Boolean => Shape::Boolean,
                _ => Shape::Own {
                    driver: "postgres",
                    name: type_name.to_owned(),
                },
            },
        }
    }

    fn settings(&self, _: u64) -> Vec<String> {
        [
            "set timezone = 'UTC'",
            "set datestyle = 'ISO, YMD'",
            "set intervalstyle = 'postgres'",
            "set extra_float_digits = 3",
            "set bytea_output = 'hex'",
            "set lc_monetary = 'C'",
            "set xmloption = 'content'",
        ]
        .map(str::to_owned)
        .into()
    }

    fn strict(&self) -> Option<&'static str> {
        None
    }

    fn script_settings(&self) -> &'static [&'static str] {
        &[
            "SET datestyle = 'ISO, YMD'",
            "SET lc_monetary = 'C'",
            "SET standard_conforming_strings = on",
        ]
    }

    fn read(&self, column: &str, shape: &Shape) -> String {
        match shape {
            // Money would come with its sign and commas.
            Shape::Decimal {
                specials: false, ..
            } => format!("{column}::numeric"),
            // `true` instead of `t`, as it is written anywhere else.
            Shape::Boolean => format!("{column}::text"),
            _ => column.to_owned(),
        }
    }

    fn order(&self, column: &str, shape: &Shape, meaning: Meaning) -> String {
        // The bytes, whatever collation the column or the database has.
        let bytes = |text: String| format!("pg_catalog.convert_to({text}, 'UTF8')");
        match (meaning, shape) {
            (Meaning::Number, Shape::Boolean) => format!("{column}::int"),
            (Meaning::Text { padded: true }, _) => {
                bytes(format!("pg_catalog.rtrim({column}::text)"))
            }
            (Meaning::Text { .. } | Meaning::Raw | Meaning::Json, _) => {
                bytes(format!("{column}::text"))
            }
            (Meaning::Uuid, Shape::Text { .. }) => {
                bytes(format!("pg_catalog.lower({column}::text)"))
            }
            _ => column.to_owned(),
        }
    }

    fn same(&self, a: &str, b: &str, shape: &Shape, nullable: bool) -> String {
        let equal = match nullable {
            true => format!("{a} is not distinct from {b}"),
            false => format!("{a} = {b}"),
        };
        let text = |name: &str| self.order(name, shape, Meaning::Raw);
        match shape {
            Shape::Own { .. } => format!("{} is not distinct from {}", text(a), text(b)),
            Shape::Text { .. } => {
                format!("{equal} and {} is not distinct from {}", text(a), text(b))
            }
            _ => equal,
        }
    }

    fn stage(&self, _: &ObjectName, number: usize) -> ObjectName {
        ObjectName::new("pg_temp", format!("otterbase_rows_{number}"))
    }

    fn lock(&self) -> &'static str {
        " for update of t"
    }

    fn update(&self, table: &str, stage: &str, on: &str, set: &[(String, String)]) -> String {
        let set: Vec<_> = set
            .iter()
            .map(|(to, from)| format!("{to} = s.{from}"))
            .collect();
        let set = set.join(", ");
        format!("update {table} as t set {set} from {stage} as s where {on}")
    }

    fn delete(&self, table: &str, stage: &str, on: &str) -> String {
        format!("delete from {table} as t using {stage} as s where {on}")
    }

    fn overriding(&self) -> &'static str {
        " overriding system value"
    }

    fn number_on(&self, table: &ObjectName, column: &str) -> Option<String> {
        let name = DIALECT.qualified_name(&table.schema, &table.name);
        let quoted = DIALECT.quote_identifier(column);
        Some(format!(
            "select pg_catalog.setval(q.id, max(t.{quoted})::bigint) from {name} as t, \
             (select pg_catalog.pg_get_serial_sequence({}, {})::regclass as id) as q \
             where q.id is not null group by q.id \
             having max(t.{quoted}) > coalesce(pg_catalog.pg_sequence_last_value(q.id), 0)",
            DIALECT.quote_literal(&name),
            DIALECT.quote_literal(column),
        ))
    }

    fn pause_triggers(&self, table: &str) -> Option<(String, String)> {
        Some((
            format!("alter table {table} disable trigger user"),
            format!("alter table {table} enable trigger user"),
        ))
    }
}
