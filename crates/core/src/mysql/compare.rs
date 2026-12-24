use crate::{
    TypeCategory,
    catalog::ObjectName,
    compare::{Meaning, RowDialect, Shape},
};

pub(super) struct MySqlRows;

impl RowDialect for MySqlRows {
    fn shape(&self, type_name: &str, category: TypeCategory) -> Shape {
        let lower = type_name.to_ascii_lowercase();
        let end = lower.find(['(', ' ']).unwrap_or(lower.len());
        let (base, rest) = lower.split_at(end);
        let numbers = rest.strip_prefix('(').and_then(|rest| rest.split_once(')'));
        let numbers = numbers.map_or("", |(numbers, _)| numbers).split(',');
        let numbers: Vec<u32> = numbers.filter_map(|n| n.trim().parse().ok()).collect();
        let first = numbers.first().copied();
        let is_unsigned = rest.contains("unsigned") || rest.contains("zerofill");
        let whole = |bits: u32| match is_unsigned {
            true => Shape::Whole {
                min: 0,
                max: (1 << bits) - 1,
            },
            false => Shape::Whole {
                min: -(1 << (bits - 1)),
                max: (1 << (bits - 1)) - 1,
            },
        };
        let text = |chars: Option<u64>, bytes: Option<u64>, padded| Shape::Text {
            chars,
            bytes,
            padded,
            nul: true,
        };
        let bytes = |max: u64, fixed| Shape::Bytes {
            max: Some(max),
            fixed,
            prefix: "0x",
        };
        let length = u64::from(first.unwrap_or(1));
        let places = first.unwrap_or(0);
        const TINY: u64 = u8::MAX as u64;
        const PLAIN: u64 = u16::MAX as u64;
        const MEDIUM: u64 = (1 << 24) - 1;
        const LONG: u64 = u32::MAX as u64;
        match base {
            "tinyint" => whole(8),
            "smallint" => whole(16),
            "mediumint" => whole(24),
            "int" | "integer" => whole(32),
            "bigint" => whole(64),
            "bool" | "boolean" => Shape::Boolean,
            // It also knows the year 0, but no others in between.
            "year" => Shape::Whole { min: 0, max: 2155 },
            "decimal" | "numeric" => {
                let digits = first.unwrap_or(10);
                let places = numbers.get(1).copied().unwrap_or(0);
                Shape::Decimal {
                    size: Some((digits.saturating_sub(places), places)),
                    specials: false,
                }
            }
            "float" => Shape::Float {
                single: true,
                specials: false,
            },
            "double" | "real" => Shape::Float {
                single: false,
                specials: false,
            },
            "char" => text(Some(length), None, true),
            "varchar" => text(Some(length), None, false),
            "tinytext" => text(None, Some(TINY), false),
            "text" => text(None, Some(PLAIN), false),
            "mediumtext" => text(None, Some(MEDIUM), false),
            "longtext" => text(None, Some(LONG), false),
            "enum" | "set" => text(None, None, false),
            "binary" => bytes(length, true),
            "varbinary" => bytes(length, false),
            "tinyblob" => bytes(TINY, false),
            "blob" => bytes(PLAIN, false),
            "mediumblob" => bytes(MEDIUM, false),
            "longblob" => bytes(LONG, false),
            "bit" => Shape::Bits {
                length: Some(length),
                varying: false,
                number: true,
            },
            "date" => Shape::Date { lax: true },
            "time" => Shape::Time { places, long: true },
            "datetime" => Shape::Moment {
                zone: false,
                places,
                lax: true,
            },
            "timestamp" => Shape::Moment {
                zone: true,
                places,
                lax: true,
            },
            "json" => Shape::Json { exact: false },
            "uuid" => Shape::Uuid,
            _ => Shape::Own {
                driver: "mysql",
                name: match category {
                    // `point` and `geometry` are written the same way.
                    TypeCategory::Geometry => base.to_owned(),
                    _ => lower.clone(),
                },
            },
        }
    }

    fn settings(&self, key_bytes: u64) -> Vec<String> {
        let sorted = key_bytes.clamp(1024, 65_536);
        vec![
            "set session time_zone = '+00:00'".into(),
            format!("set session max_sort_length = {sorted}"),
            // Each key takes up its longest length.
            format!(
                "set session sort_buffer_size = \
                 cast(greatest(@@session.sort_buffer_size, {}) as signed)",
                (sorted * 256).max(4 << 20)
            ),
        ]
    }

    fn strict(&self) -> Option<&'static str> {
        // Days that aren't any can be there, and stay as they are.
        Some(
            "set session sql_mode = 'STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO,ALLOW_INVALID_DATES,\
             NO_ENGINE_SUBSTITUTION'",
        )
    }

    fn script_settings(&self) -> &'static [&'static str] {
        &[
            "SET NAMES utf8mb4",
            "SET time_zone = '+00:00'",
            "SET sql_mode = 'STRICT_ALL_TABLES,NO_AUTO_VALUE_ON_ZERO,ALLOW_INVALID_DATES'",
        ]
    }

    fn read(&self, column: &str, shape: &Shape) -> String {
        match shape {
            // The server only shows six digits of it.
            Shape::Float { single: true, .. } => format!("({column} + 0e0)"),
            _ => column.to_owned(),
        }
    }

    fn order(&self, column: &str, shape: &Shape, meaning: Meaning) -> String {
        let bytes = |text: &str| format!("cast(convert({text} using utf8mb4) as binary)");
        match (meaning, shape) {
            (Meaning::Text { padded: true }, _) => bytes(&format!("rtrim({column})")),
            (Meaning::Text { .. } | Meaning::Raw | Meaning::Json, _) => bytes(column),
            (Meaning::Uuid, _) => bytes(&format!("lower(cast({column} as char))")),
            _ => column.to_owned(),
        }
    }

    fn same(&self, a: &str, b: &str, shape: &Shape, nullable: bool) -> String {
        let equal = match nullable {
            true => "<=>",
            false => "=",
        };
        let sql = format!("{a} {equal} {b}");
        match shape {
            Shape::Text { .. } => format!("{sql} and cast({a} as binary) <=> cast({b} as binary)"),
            _ => sql,
        }
    }

    fn stage(&self, table: &ObjectName, number: usize) -> ObjectName {
        // It hides a table with the same name, so that one is unlikely.
        let name = format!("otterbase_rows_{}_{number}", std::process::id());
        ObjectName::new(table.schema.clone(), name)
    }

    fn lock(&self) -> &'static str {
        " for update"
    }

    fn update(&self, table: &str, stage: &str, on: &str, set: &[(String, String)]) -> String {
        let set: Vec<_> = set
            .iter()
            .map(|(to, from)| format!("t.{to} = s.{from}"))
            .collect();
        format!(
            "update {table} as t join {stage} as s on {on} set {}",
            set.join(", ")
        )
    }

    fn delete(&self, table: &str, stage: &str, on: &str) -> String {
        format!("delete t from {table} as t join {stage} as s on {on}")
    }

    fn pause_keys(&self) -> Option<(&'static str, &'static str)> {
        Some((
            "set session foreign_key_checks = 0",
            "set session foreign_key_checks = 1",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dialect as _, mysql::MySqlDialect};

    #[test]
    fn types_say_what_they_hold() {
        let shape = |name: &str| MySqlRows.shape(name, MySqlDialect.type_category(name));
        let whole = |min, max| Shape::Whole { min, max };
        assert_eq!(shape("tinyint(1)"), whole(-128, 127));
        assert_eq!(shape("bigint unsigned"), whole(0, u64::MAX.into()));
        assert_eq!(shape("int(8) unsigned zerofill"), whole(0, u32::MAX.into()));
        let decimal = Shape::Decimal {
            size: Some((8, 2)),
            specials: false,
        };
        assert_eq!(shape("decimal(10,2)"), decimal);
        assert!(matches!(
            shape("varchar(20)"),
            Shape::Text {
                chars: Some(20),
                ..
            }
        ));
    }
}
