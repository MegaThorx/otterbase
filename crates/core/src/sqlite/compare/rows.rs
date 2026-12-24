//! Rows of SQLite next to those of another database.

use crate::{
    TypeCategory,
    catalog::{Column, ObjectName, Relation},
    compare::{KnownDefault, MappedType, Meaning, Role, RowDialect, Shape},
    dialect::Dialect as _,
    sqlite::{
        SqliteDialect,
        ddl::text::{alias, has_option, is_constant},
        definition::IndexText,
        dialect::unquoted,
        introspect::STRICT,
        value::{Affinity, hex_digits},
    },
};

/// Numbers with more digits than this can come back as others.
const DIGITS: u32 = 15;

pub(in crate::sqlite) struct SqliteRows;

/// The numbers in the parentheses of a type.
fn numbers(type_name: &str) -> Vec<u32> {
    let inside = type_name
        .split_once('(')
        .and_then(|(_, rest)| rest.split_once(')'));
    let inside = inside.map_or("", |(inside, _)| inside).split(',');
    inside.filter_map(|n| n.trim().parse().ok()).collect()
}

/// What somebody who wrote this type meant, as far as any database knows it.
/// SQLite itself takes anything.
fn meant(type_name: &str, category: TypeCategory) -> Option<Shape> {
    let lower = type_name.trim().to_ascii_lowercase();
    let base = lower.split(['(', ' ']).next().unwrap_or_default();
    let numbers = numbers(&lower);
    let bytes = Shape::Bytes {
        max: None,
        fixed: false,
        prefix: "0x",
    };
    let text = |chars: Option<u32>| Shape::Text {
        chars: chars.map(u64::from),
        bytes: None,
        padded: false,
        nul: true,
    };
    let moment = |zone| Shape::Moment {
        zone,
        places: 6,
        lax: false,
    };
    let decimal = || Shape::Decimal {
        size: numbers.first().map(|digits| {
            let places = numbers.get(1).copied().unwrap_or(0);
            (digits.saturating_sub(places), places)
        }),
        specials: false,
    };
    Some(match base {
        "" | "any" => return None,
        "bool" | "boolean" => Shape::Boolean,
        "json" | "jsonb" => Shape::Json { exact: true },
        "uuid" | "guid" | "uniqueidentifier" => Shape::Uuid,
        "date" => Shape::Date { lax: false },
        "time" => Shape::Time {
            places: 6,
            long: false,
        },
        "timestamptz" => moment(true),
        "datetime" | "datetime2" | "timestamp" => {
            moment(lower.contains("with time zone") || lower.contains("with local"))
        }
        _ => match Affinity::of(&lower) {
            Affinity::Integer => Shape::Whole {
                min: i64::MIN.into(),
                max: i64::MAX.into(),
            },
            Affinity::Real => Shape::Float {
                single: false,
                specials: true,
            },
            Affinity::Text => text(numbers.first().copied().filter(|chars| *chars > 0)),
            Affinity::None => bytes,
            Affinity::Numeric => match category {
                TypeCategory::Number => decimal(),
                TypeCategory::Binary => bytes,
                _ => text(None),
            },
        },
    })
}

impl SqliteRows {
    fn affinity(shape: &Shape) -> Affinity {
        match shape {
            Shape::Loose { affinity, .. } => *affinity,
            _ => Affinity::None,
        }
    }
}

impl RowDialect for SqliteRows {
    fn shape(&self, type_name: &str, category: TypeCategory) -> Shape {
        Shape::Loose {
            affinity: Affinity::of(type_name),
            meant: meant(type_name, category).map(Box::new),
        }
    }

    fn column_shape(&self, table: &Relation, column: &Column) -> Shape {
        let shape = self.shape(&column.type_name, column.category);
        let is_any = column.type_name.trim().eq_ignore_ascii_case("any");
        match shape {
            // Only a strict table leaves its values alone.
            Shape::Loose { meant, .. } if is_any && !has_option(table, STRICT) => Shape::Loose {
                affinity: Affinity::Numeric,
                meant,
            },
            shape => shape,
        }
    }

    fn settings(&self, _: u64) -> Vec<String> {
        Vec::new()
    }

    fn strict(&self) -> Option<&'static str> {
        None
    }

    fn script_settings(&self) -> &'static [&'static str] {
        &[]
    }

    fn read(&self, column: &str, _: &Shape) -> String {
        column.to_owned()
    }

    fn order(&self, column: &str, shape: &Shape, meaning: Meaning) -> String {
        let affinity = Self::affinity(shape);
        let text = || match affinity {
            Affinity::Text => column.to_owned(),
            _ => format!("cast({column} as text)"),
        };
        match meaning {
            Meaning::Stored {
                affinity: Affinity::Text,
            } if affinity != Affinity::Text => format!(
                "case when typeof({column}) in ('integer', 'real') then cast({column} as text) \
                 else {column} end collate binary"
            ),
            // 1 and 1.0 can be next to each other.
            Meaning::Stored { .. } => format!("{column} collate binary, typeof({column})"),
            Meaning::Text { padded: true } => format!("rtrim({}, ' ') collate binary", text()),
            Meaning::Text { .. } | Meaning::Raw | Meaning::Json => {
                format!("{} collate binary", text())
            }
            Meaning::Uuid => format!("lower(replace({}, '-', '')) collate binary", text()),
            Meaning::Bits { number: true } => {
                format!("length(ltrim({column}, '0')), ltrim({column}, '0') collate binary")
            }
            _ => format!("{column} collate binary"),
        }
    }

    fn same(&self, a: &str, b: &str, _: &Shape, nullable: bool) -> String {
        let equal = if nullable { "is" } else { "=" };
        // The first one is for an index with another collation.
        format!("{a} {equal} {b} and {a} {equal} {b} collate binary and typeof({a}) = typeof({b})")
    }

    fn stage(&self, _: &ObjectName, number: usize) -> ObjectName {
        ObjectName::new("temp", format!("otterbase_rows_{number}"))
    }

    fn stage_key(&self, stage: &ObjectName, columns: &str) -> Option<String> {
        let name = format!("{}_key", stage.name);
        Some(format!(
            "create index temp.{} on {} ({columns})",
            SqliteDialect.quote_identifier(&name),
            SqliteDialect.quote_identifier(&stage.name),
        ))
    }

    /// Only one connection writes at a time, and it does already.
    fn lock(&self) -> &'static str {
        ""
    }

    fn update(&self, table: &str, stage: &str, on: &str, set: &[(String, String)]) -> String {
        let set: Vec<_> = set
            .iter()
            .map(|(to, from)| format!("{to} = s.{from}"))
            .collect();
        let set = set.join(", ");
        format!("update or abort {table} as t set {set} from {stage} as s where {on}")
    }

    fn delete(&self, table: &str, stage: &str, on: &str) -> String {
        format!("delete from {table} as t where exists (select 1 from {stage} as s where {on})")
    }

    fn defer_keys(&self) -> Option<(&'static str, &'static str)> {
        Some((
            "pragma defer_foreign_keys = on",
            "select foreign_keys from pragma_foreign_keys",
        ))
    }

    fn adds_foreign_keys(&self) -> bool {
        false
    }

    fn is_numbered(&self, table: &Relation, column: &Column) -> bool {
        alias(table).is_some_and(|alias| alias.name == column.name)
    }

    fn only_numbers_key(&self) -> bool {
        true
    }

    fn index_table(&self, table: &ObjectName) -> String {
        SqliteDialect.quote_identifier(&table.name)
    }

    fn index_for(&self, definition: &str, table: &ObjectName) -> Option<String> {
        let range = IndexText::read(definition)?.table;
        let mut text = definition.to_owned();
        if unquoted(&text[range.clone()]) != table.name {
            text.replace_range(range, &self.index_table(table));
        }
        Some(text)
    }

    fn product(&self, _: &str) -> &'static str {
        "SQLite"
    }

    fn fits_name(&self, _: &str) -> bool {
        true
    }

    fn type_for(&self, shape: &Shape, labels: &[String], role: Role) -> MappedType {
        let mut note = None;
        let sized = |name: &str, size: Option<u64>| match size {
            Some(size) => format!("{name}({size})"),
            None => name.to_owned(),
        };
        let name = match shape {
            Shape::Loose { .. } => return self.type_for(shape.meant(), labels, role),
            Shape::Boolean => "boolean".into(),
            Shape::Whole { max, .. } => {
                if *max > i64::MAX.into() {
                    note = Some("only holds whole numbers up to 9223372036854775807".into());
                }
                "integer".into()
            }
            _ if role.is_numbered => "integer".into(),
            Shape::Decimal { size, .. } => {
                if size.is_none_or(|(before, places)| before + places > DIGITS) {
                    note = Some(format!(
                        "keeps about {DIGITS} digits of a number. Rows with more are reported. As \
                         text it would keep all"
                    ));
                }
                match size {
                    Some((before, places)) => format!("decimal({},{places})", before + places),
                    None => "numeric".into(),
                }
            }
            Shape::Float { .. } => "real".into(),
            Shape::Text { .. } if !labels.is_empty() => {
                note = Some("is text, which takes more than the values of the list".into());
                "text".into()
            }
            Shape::Text {
                chars,
                padded: true,
                ..
            } => sized("character", *chars),
            Shape::Text { chars, .. } => sized(chars.map_or("text", |_| "varchar"), *chars),
            Shape::Bytes { .. } => "blob".into(),
            Shape::Bits { .. } => {
                note = Some("is stored as text".into());
                "text".into()
            }
            Shape::Date { .. } => "date".into(),
            Shape::Time { .. } => "time".into(),
            Shape::Moment { zone, .. } => {
                if *zone {
                    note = Some("holds times in UTC".into());
                }
                "datetime".into()
            }
            // As anything else, some could be taken for a number.
            Shape::Json { .. } | Shape::Uuid => "text".into(),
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
        let mut default = default.trim();
        while let Some(inner) = default
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
            && !inner.contains(['(', ')'])
        {
            default = inner.trim();
        }
        let lower = default.to_ascii_lowercase();
        Some(match lower.as_str() {
            "null" => KnownDefault::Null,
            "true" | "false" => KnownDefault::Value(lower),
            "current_timestamp" => KnownDefault::Now,
            _ if default.starts_with('\'') && is_constant(default) => {
                KnownDefault::Value(unquoted(default))
            }
            _ if lower.starts_with("x'") => {
                let digits = lower[1..].trim_matches('\'');
                let text = format!("0x{digits}");
                hex_digits(&text)?;
                KnownDefault::Value(text)
            }
            // `inf` and the like are names here.
            _ if default.parse::<f64>().is_ok_and(f64::is_finite) => {
                KnownDefault::Value(default.to_owned())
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
        match default {
            KnownDefault::Null => Some("NULL".into()),
            KnownDefault::Value(value) => Some(SqliteDialect.literal(type_name, value)),
            KnownDefault::Now => {
                matches!(shape.meant(), Shape::Moment { .. }).then(|| "CURRENT_TIMESTAMP".into())
            }
            KnownDefault::Uuid => None,
        }
    }

    fn collations(&self) -> &'static str {
        "select name from pragma_collation_list"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_understood() {
        let value = |text: &str| Some(KnownDefault::Value(text.to_owned()));
        for (text, wanted) in [
            ("'a''b'", value("a'b")),
            ("('x')", value("x")),
            ("-5", value("-5")),
            ("(0.50)", value("0.50")),
            ("TRUE", value("true")),
            ("x'0AFF'", value("0x0aff")),
            ("x'0'", None),
            ("null", Some(KnownDefault::Null)),
            ("CURRENT_TIMESTAMP", Some(KnownDefault::Now)),
            ("(datetime('now'))", None),
            ("'a' || 'b'", None),
            ("(1) + (2)", None),
            ("1 + 2", None),
            ("inf", None),
            ("abs(5)", None),
        ] {
            assert_eq!(SqliteRows.read_default(text), wanted, "{text}");
        }
    }

    #[test]
    fn types_say_what_is_meant() {
        let whole = Shape::Whole {
            min: i64::MIN.into(),
            max: i64::MAX.into(),
        };
        for (name, wanted) in [
            ("INTEGER", Some(whole.clone())),
            ("tinyint(1)", Some(whole)),
            ("", None),
            ("ANY", None),
            ("boolean", Some(Shape::Boolean)),
            (
                "decimal(10, 2)",
                Some(Shape::Decimal {
                    size: Some((8, 2)),
                    specials: false,
                }),
            ),
            (
                "timestamp with time zone",
                Some(Shape::Moment {
                    zone: true,
                    places: 6,
                    lax: false,
                }),
            ),
        ] {
            let category = SqliteDialect.type_category(name);
            assert_eq!(meant(name, category), wanted, "{name}");
        }
    }
}
