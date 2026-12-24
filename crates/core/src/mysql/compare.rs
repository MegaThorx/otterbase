use super::MySqlDialect;
use crate::{
    Dialect as _, TypeCategory,
    catalog::ObjectName,
    compare::{KnownDefault, MappedType, Meaning, Role, RowDialect, Shape},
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
                    // MariaDB only knows the long name.
                    _ if base == "geomcollection" => "geometrycollection".into(),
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
            Shape::Float { single: true, .. } => format!("({column} * 1e0)"),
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

    fn index_table(&self, table: &ObjectName) -> String {
        MySqlDialect.qualified_name(&table.schema, &table.name)
    }

    fn product(&self, version: &str) -> &'static str {
        match version.contains("MariaDB") {
            true => "MariaDB",
            false => "MySQL",
        }
    }

    fn fits_name(&self, name: &str) -> bool {
        name.chars().count() <= 64 && !name.ends_with(' ')
    }

    fn has_own_index_names(&self) -> bool {
        true
    }

    fn type_for(&self, shape: &Shape, labels: &[String], role: Role) -> MappedType {
        /// More of them don't fit into the key of an index.
        const KEY: u64 = 255;
        let mut note = None;
        let mut mapped = MappedType::default();
        // Whatever sorts or finds text by its own rules would take different
        // values for the same.
        let exact = || Some("utf8mb4_bin".to_owned());
        let is_key = role.is_key || role.is_reference;
        let text = |chars: Option<u64>, note: &mut Option<String>| match chars {
            Some(chars) if chars <= if is_key { 768 } else { 4000 } => {
                format!("varchar({chars})")
            }
            _ if is_key => {
                *note = Some(format!(
                    "only holds {KEY} characters, as it is part of a key or an index"
                ));
                format!("varchar({KEY})")
            }
            _ => "longtext".into(),
        };
        mapped.name = match shape {
            Shape::Loose { .. } => return self.type_for(shape.meant(), labels, role),
            Shape::Boolean => "tinyint(1)".into(),
            Shape::Whole { min, max } => {
                let unsigned = if *min >= 0 && *max > i128::from(i64::MAX) {
                    " unsigned"
                } else {
                    ""
                };
                let fits = |bits: u32| *min >= -(1 << (bits - 1)) && *max < 1 << (bits - 1);
                match () {
                    () if fits(16) => "smallint".into(),
                    () if fits(32) => "int".into(),
                    () => format!("bigint{unsigned}"),
                }
            }
            Shape::Decimal {
                size: Some((before, places)),
                ..
            } if before + places <= 65 && *places <= 30 => {
                format!("decimal({},{places})", (before + places).max(1))
            }
            Shape::Decimal { .. } => {
                note = Some("only holds 35 digits before the point and 30 after it".into());
                "decimal(65,30)".into()
            }
            Shape::Float { single: true, .. } => "float".into(),
            Shape::Float { single: false, .. } => "double".into(),
            Shape::Text { .. } if !labels.is_empty() => {
                let mut same: Vec<_> = labels.iter().map(|label| label.to_lowercase()).collect();
                same.sort();
                same.dedup();
                let is_plain = |label: &String| !label.contains(',') && !label.ends_with(' ');
                match same.len() == labels.len() && labels.iter().all(is_plain) {
                    true => {
                        let labels = labels.iter().map(|label| MySqlDialect.quote_literal(label));
                        format!("enum({})", labels.collect::<Vec<_>>().join(","))
                    }
                    false => {
                        note = Some("is text, which takes more than the values of the list".into());
                        mapped.collation = exact();
                        format!("varchar({KEY})")
                    }
                }
            }
            Shape::Text {
                chars: Some(chars),
                padded: true,
                ..
            } if *chars <= 255 => {
                mapped.collation = is_key.then(exact).flatten();
                format!("char({chars})")
            }
            Shape::Text { chars, .. } => {
                mapped.collation = is_key.then(exact).flatten();
                text(*chars, &mut note)
            }
            Shape::Bytes { max, fixed, .. } => match max {
                Some(max) if *fixed && *max <= 255 => format!("binary({max})"),
                Some(max) if *max <= 3000 => format!("varbinary({max})"),
                _ if is_key => {
                    note = Some(format!(
                        "only holds {KEY} bytes, as it is part of a key or an index"
                    ));
                    format!("varbinary({KEY})")
                }
                _ => "longblob".into(),
            },
            Shape::Bits {
                length: Some(length),
                varying: false,
                ..
            } if *length <= 64 => format!("bit({length})"),
            Shape::Bits { length, .. } => {
                note = Some("is stored as text".into());
                text(*length, &mut note)
            }
            Shape::Date { .. } => "date".into(),
            Shape::Time { places: 0, .. } => "time".into(),
            Shape::Time { places, .. } => format!("time({places})"),
            Shape::Moment { zone, places, .. } => {
                if *zone {
                    note = Some("holds times in UTC, without saying so".into());
                }
                match places {
                    0 => "datetime".into(),
                    _ => format!("datetime({places})"),
                }
            }
            Shape::Json { .. } => "json".into(),
            Shape::Uuid => {
                mapped.collation = exact();
                "char(36)".into()
            }
            // MySQL and MariaDB have the same ones.
            Shape::Own {
                driver: "mysql",
                name,
            } if MySqlDialect.type_category(name) == TypeCategory::Geometry => name.clone(),
            Shape::Own { name, .. } => {
                let name = name.clone();
                let mapped = text(None, &mut note);
                let more = note
                    .take()
                    .map_or(String::new(), |note| format!(", and {note}"));
                note = Some(format!("is {name}, stored as text{more}"));
                mapped
            }
        };
        mapped.note = note;
        mapped
    }

    fn read_default(&self, default: &str) -> Option<KnownDefault> {
        let default = default.trim();
        let bare = default
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap_or(default);
        let lower = bare.to_ascii_lowercase();
        // MySQL puts the character set before texts in expressions.
        let quoted = match lower.starts_with("_utf8") {
            true => bare.find('\'').map_or(bare, |at| &bare[at..]),
            false => bare,
        };
        if let Some(rest) = quoted.strip_prefix('\'') {
            let mut value = String::new();
            let mut chars = rest.chars();
            loop {
                match chars.next()? {
                    '\\' => value.push(match chars.next()? {
                        '0' => '\0',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'Z' => '\x1a',
                        'b' => '\x08',
                        other => other,
                    }),
                    '\'' => match chars.next() {
                        Some('\'') => value.push('\''),
                        None => return Some(KnownDefault::Value(value)),
                        Some(_) => return None,
                    },
                    other => value.push(other),
                }
            }
        }
        if let Some(bits) = lower
            .strip_prefix("b'")
            .and_then(|rest| rest.strip_suffix('\''))
        {
            return Some(KnownDefault::Value(bits.to_owned()));
        }
        if let Some(digits) = lower
            .strip_prefix("x'")
            .and_then(|rest| rest.strip_suffix('\''))
        {
            return Some(KnownDefault::Value(format!("0x{digits}")));
        }
        Some(match lower.split('(').next().unwrap_or_default() {
            "null" => KnownDefault::Null,
            _ if lower.contains("on update") => return None,
            "current_timestamp" | "now" if !lower.contains(' ') => KnownDefault::Now,
            "uuid" => KnownDefault::Uuid,
            _ if lower.parse::<f64>().is_ok_and(f64::is_finite) => {
                KnownDefault::Value(bare.to_owned())
            }
            _ => return None,
        })
    }

    fn write_default(
        &self,
        default: &KnownDefault,
        type_name: &str,
        shape: &Shape,
    ) -> Option<String> {
        // Long values only take an expression.
        let is_long = ["text", "blob", "json"]
            .iter()
            .any(|end| type_name.ends_with(end));
        Some(match default {
            KnownDefault::Null => "NULL".into(),
            KnownDefault::Value(value) => {
                let literal = MySqlDialect.literal(type_name, value);
                match is_long {
                    true => format!("({literal})"),
                    false => literal,
                }
            }
            KnownDefault::Now => match shape {
                Shape::Moment { places: 0, .. } => "CURRENT_TIMESTAMP".into(),
                Shape::Moment { places, .. } => format!("CURRENT_TIMESTAMP({places})"),
                _ => return None,
            },
            KnownDefault::Uuid if matches!(shape, Shape::Text { .. } | Shape::Uuid) => {
                "(uuid())".into()
            }
            KnownDefault::Uuid => return None,
        })
    }

    fn table_options(&self) -> Vec<String> {
        vec!["engine=InnoDB".into(), "collate=utf8mb4_unicode_ci".into()]
    }

    fn collations(&self) -> &'static str {
        "select collation_name from information_schema.collations union \
         select concat(character_set_name, '_', collation_name) \
         from information_schema.collation_character_set_applicability"
    }

    fn common_collation(&self, name: &str) -> Option<String> {
        let ending = match name.ends_with("_bin") || name.ends_with("_cs") {
            true => "bin",
            false => "unicode_ci",
        };
        Some(format!("utf8mb4_{ending}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn defaults_are_understood() {
        let value = |text: &str| Some(KnownDefault::Value(text.to_owned()));
        for (text, wanted) in [
            ("'a''b\\'c\\\\'", value("a'b'c\\")),
            ("('x')", value("x")),
            ("(_utf8mb4'it\\'s')", value("it's")),
            ("b'101'", value("101")),
            ("-1.50", value("-1.50")),
            ("NULL", Some(KnownDefault::Null)),
            ("current_timestamp(6)", Some(KnownDefault::Now)),
            ("CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP", None),
            ("(uuid())", Some(KnownDefault::Uuid)),
            ("(1 + 1)", None),
            ("'a' 'b'", None),
            ("(now() + interval 1 day)", None),
        ] {
            assert_eq!(MySqlRows.read_default(text), wanted, "{text}");
        }
    }
}
