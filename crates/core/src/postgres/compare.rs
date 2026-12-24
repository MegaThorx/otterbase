use super::PostgresDialect;
use crate::{
    Dialect, TypeCategory,
    catalog::ObjectName,
    compare::{KnownDefault, MappedType, Meaning, Role, RowDialect, Shape},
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

    fn index_table(&self, table: &ObjectName) -> String {
        DIALECT.qualified_name(&table.schema, &table.name)
    }

    fn product(&self, _: &str) -> &'static str {
        "PostgreSQL"
    }

    /// Longer ones are cut without an error.
    fn fits_name(&self, name: &str) -> bool {
        name.len() <= 63
    }

    fn type_for(&self, shape: &Shape, labels: &[String], role: Role) -> MappedType {
        let sized = |name: &str, size: Option<u64>| match size {
            Some(size) => format!("{name}({size})"),
            None => name.to_owned(),
        };
        let mut note = None;
        let name = match shape {
            Shape::Loose { .. } => return self.type_for(shape.meant(), labels, role),
            Shape::Boolean => "boolean".into(),
            Shape::Whole { min, max } => {
                let fits = |bits: u32| *min >= -(1 << (bits - 1)) && *max < 1 << (bits - 1);
                match () {
                    () if fits(16) => "smallint".into(),
                    () if fits(32) => "integer".into(),
                    () if fits(64) => "bigint".into(),
                    // Only whole numbers of a certain size can count.
                    () if role.is_numbered => {
                        note = Some("only holds numbers up to 9223372036854775807".into());
                        "bigint".into()
                    }
                    () => "numeric(20,0)".into(),
                }
            }
            Shape::Decimal { size: None, .. } => "numeric".into(),
            Shape::Decimal {
                size: Some((before, places)),
                ..
            } => format!("numeric({},{places})", (before + places).max(1)),
            Shape::Float { single: true, .. } => "real".into(),
            Shape::Float { single: false, .. } => "double precision".into(),
            Shape::Text { .. } if !labels.is_empty() => {
                note = Some("is text, which takes more than the values of the list".into());
                "text".into()
            }
            Shape::Text {
                chars,
                padded: true,
                ..
            } => sized("character", *chars),
            Shape::Text {
                chars: Some(chars), ..
            } => sized("character varying", Some(*chars)),
            Shape::Text { chars: None, .. } => "text".into(),
            Shape::Bytes { max, fixed, .. } => {
                if *fixed || max.is_some_and(|max| max < 1000) {
                    note = Some("takes bytes of any length".into());
                }
                "bytea".into()
            }
            Shape::Bits {
                length, varying, ..
            } => match varying {
                true => sized("bit varying", *length),
                false => sized("bit", *length),
            },
            Shape::Date { .. } => "date".into(),
            Shape::Time { places, long } => {
                if *long {
                    note = Some("only holds times of a day".into());
                }
                format!("time({places}) without time zone")
            }
            Shape::Moment { zone, places, .. } => match zone {
                true => format!("timestamp({places}) with time zone"),
                false => format!("timestamp({places}) without time zone"),
            },
            Shape::Json { .. } => "jsonb".into(),
            Shape::Uuid => "uuid".into(),
            Shape::Own { name, .. } => {
                note = Some(format!("is {name}, stored as text"));
                "text".into()
            }
        };
        MappedType {
            name,
            collation: None,
            note,
        }
    }

    fn read_default(&self, default: &str) -> Option<KnownDefault> {
        let default = default.trim();
        let value = match default.strip_prefix('\'') {
            Some(rest) => {
                let mut end = 0;
                let bytes = rest.as_bytes();
                while end < bytes.len() {
                    match (bytes[end], bytes.get(end + 1)) {
                        (b'\'', Some(b'\'')) => end += 2,
                        (b'\'', _) => break,
                        _ => end += 1,
                    }
                }
                let cast = rest.get(end + 1..)?;
                let is_cast = cast.strip_prefix("::").is_some_and(is_type);
                (cast.is_empty() || is_cast).then(|| rest[..end].replace("''", "'"))?
            }
            None => {
                let bare = match default.split_once("::") {
                    Some((bare, cast)) if is_type(cast) => bare,
                    Some(_) => return None,
                    None => default,
                };
                // `(-5)`, but not `(1) + (2)`.
                let inner = bare
                    .strip_prefix('(')
                    .and_then(|rest| rest.strip_suffix(')'));
                let bare = inner.unwrap_or(bare);
                let bare = bare.strip_suffix("()").unwrap_or(bare);
                match bare.to_ascii_lowercase().as_str() {
                    "null" => return Some(KnownDefault::Null),
                    "true" | "false" => bare.to_ascii_lowercase(),
                    "now"
                    | "current_timestamp"
                    | "transaction_timestamp"
                    | "localtimestamp"
                    | "statement_timestamp"
                    | "clock_timestamp" => return Some(KnownDefault::Now),
                    "gen_random_uuid" | "uuid_generate_v4" => return Some(KnownDefault::Uuid),
                    number if number.parse::<f64>().is_ok_and(f64::is_finite) => bare.to_owned(),
                    _ => return None,
                }
            }
        };
        Some(KnownDefault::Value(value))
    }

    fn write_default(
        &self,
        default: &KnownDefault,
        type_name: &str,
        shape: &Shape,
    ) -> Option<String> {
        Some(match default {
            KnownDefault::Null => "NULL".into(),
            KnownDefault::Value(value) => DIALECT.literal(type_name, value),
            KnownDefault::Now if matches!(shape, Shape::Moment { .. }) => {
                "CURRENT_TIMESTAMP".into()
            }
            KnownDefault::Uuid if *shape == Shape::Uuid => "gen_random_uuid()".into(),
            KnownDefault::Uuid if matches!(shape, Shape::Text { .. }) => {
                "gen_random_uuid()::text".into()
            }
            _ => return None,
        })
    }

    fn collations(&self) -> &'static str {
        "select collname from pg_catalog.pg_collation"
    }
}

/// Whether this is the name of a type and nothing more. The server writes
/// keywords in capitals, and names with capitals in quotes.
fn is_type(text: &str) -> bool {
    let is_plain = |c: char| c.is_alphanumeric() || " _,().".contains(c);
    let names = text.split('"').step_by(2);
    let has_capitals = |name: &str| name.chars().any(char::is_uppercase);
    let is_plain = |name: &str| name.chars().all(is_plain) && !has_capitals(name);
    text.matches('"').count().is_multiple_of(2)
        && names.clone().all(is_plain)
        && !text.starts_with("reg")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_understood() {
        let value = |text: &str| Some(KnownDefault::Value(text.to_owned()));
        for (text, wanted) in [
            ("'a''b'::text", value("a'b")),
            ("'x'::character varying(3)", value("x")),
            ("'-5'::integer", value("-5")),
            ("(-5)", value("-5")),
            ("0.50", value("0.50")),
            ("true", value("true")),
            ("NULL::character varying", Some(KnownDefault::Null)),
            ("now()", Some(KnownDefault::Now)),
            ("CURRENT_TIMESTAMP", Some(KnownDefault::Now)),
            ("gen_random_uuid()", Some(KnownDefault::Uuid)),
            ("nextval('s.a_id_seq'::regclass)", None),
            ("('a'::text || 'b'::text)", None),
            ("'a'::text || 'b'::text", None),
            ("(5)::numeric / (2)::numeric", None),
            ("(1) + (2)", None),
            ("'a'::text IS NULL", None),
            ("5::numeric", value("5")),
            ("'good'::s.\"Mood\"", value("good")),
            ("(now() + '1 day'::interval)", None),
        ] {
            assert_eq!(PostgresRows.read_default(text), wanted, "{text}");
        }
    }
}
