use serde::{Deserialize, Serialize};

use super::{SortKey, TableColumn};
use crate::{
    Dialect, TypeCategory,
    dialect::{TokenKind, tokens},
};

/// Which rows to show.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub conditions: Vec<Condition>,
    /// Rows that meet one condition are enough. Otherwise they must meet all.
    pub any: bool,
    /// A condition in SQL, which rows must meet as well. Ignored in memory.
    pub sql: String,
}

/// What a column must be like.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    pub column: String,
    pub operator: Operator,
    /// As the user wrote it. A list is divided by commas, a range by ` .. `.
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operator {
    Is,
    /// Finds NULL as well, unlike `<>` in SQL.
    IsNot,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    Between,
    Contains,
    ContainsNot,
    StartsWith,
    EndsWith,
    Matches,
    In,
    NotIn,
    IsNull,
    IsNotNull,
}

impl Operator {
    pub const ALL: [Self; 16] = [
        Self::Is,
        Self::IsNot,
        Self::Less,
        Self::LessOrEqual,
        Self::Greater,
        Self::GreaterOrEqual,
        Self::Between,
        Self::Contains,
        Self::ContainsNot,
        Self::StartsWith,
        Self::EndsWith,
        Self::Matches,
        Self::In,
        Self::NotIn,
        Self::IsNull,
        Self::IsNotNull,
    ];

    pub fn needs_value(self) -> bool {
        !matches!(self, Self::IsNull | Self::IsNotNull)
    }

    /// Whether it looks at the text instead of the value.
    pub fn is_textual(self) -> bool {
        use Operator::*;
        matches!(
            self,
            Contains | ContainsNot | StartsWith | EndsWith | Matches
        )
    }
}

/// `a, "b, c", 'd'` as its parts.
fn list(value: &str) -> Vec<String> {
    let value = value.trim();
    let value = value
        .strip_prefix('(')
        .and_then(|v| v.strip_suffix(')'))
        .unwrap_or(value);
    let mut items = Vec::new();
    let mut rest = value.trim_start();
    while !rest.is_empty() {
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''));
        let (item, after) = match quote.and_then(|quote| quoted(&rest[1..], quote)) {
            Some((item, after)) => (item, after.split_once(',').map_or("", |(_, after)| after)),
            None => {
                let (item, after) = rest.split_once(',').unwrap_or((rest, ""));
                (item.trim().to_owned(), after)
            }
        };
        if quote.is_some() || !item.is_empty() {
            items.push(item);
        }
        rest = after.trim_start();
    }
    items
}

/// The text up to a quote that isn't doubled, and what follows it.
fn quoted(text: &str, quote: char) -> Option<(String, &str)> {
    let mut item = String::new();
    let mut chars = text.char_indices().peekable();
    while let Some((ix, c)) = chars.next() {
        if c != quote {
            item.push(c);
        } else if chars.next_if(|(_, next)| *next == quote).is_some() {
            item.push(quote);
        } else {
            return Some((item, &text[ix + 1..]));
        }
    }
    None
}

fn range(value: &str) -> Option<(&str, &str)> {
    let (from, to) = value.split_once("..")?;
    Some((from.trim(), to.trim()))
}

/// Keeps the wildcards of `LIKE` from meaning anything.
fn pattern(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

impl Condition {
    pub fn new(column: impl Into<String>, operator: Operator, value: impl Into<String>) -> Self {
        Self {
            column: column.into(),
            operator,
            value: value.into(),
        }
    }

    /// Rows with exactly this value in the column.
    pub fn cell(column: impl Into<String>, value: Option<&str>) -> Self {
        match value {
            Some(value) => Self::new(column, Operator::Is, value),
            None => Self::new(column, Operator::IsNull, ""),
        }
    }

    pub fn sql(&self, column: &TableColumn, dialect: &dyn Dialect) -> Result<String, String> {
        let name = dialect.quote_identifier(&column.name);
        let literal = |text: &str| dialect.literal(&column.type_name, text);
        let is_null = dialect.is_null(&name, column.category);
        let printed = || match column.category {
            TypeCategory::Text => name.clone(),
            _ => dialect.printed(&name, &column.type_name),
        };
        // Some types, such as `json`, can't be compared at all.
        let has_equality = !matches!(
            column.category,
            TypeCategory::Json | TypeCategory::Xml | TypeCategory::Geometry | TypeCategory::Other
        );
        let equals = |text: &str| match has_equality {
            true => format!("{name} = {}", literal(text)),
            false => dialect.prints(&name, &column.type_name, text),
        };
        let compare = |operator: &str| format!("{name} {operator} {}", literal(&self.value));
        let like = |pattern: String| dialect.matches_pattern(&printed(), &pattern);
        let text = pattern(&self.value);
        if column.category == TypeCategory::Number && dialect.guesses_numbers() {
            let values = match self.operator {
                Operator::Between => range(&self.value).map_or(Vec::new(), |(from, to)| {
                    vec![from.to_owned(), to.to_owned()]
                }),
                Operator::In | Operator::NotIn => list(&self.value),
                operator if operator.is_textual() || !operator.needs_value() => Vec::new(),
                _ => vec![self.value.clone()],
            };
            let is_number = |text: &str| text.trim().parse().is_ok_and(f64::is_finite);
            if let Some(wrong) = values.iter().find(|value| !is_number(value)) {
                return Err(format!("“{wrong}” isn't a number."));
            }
        }
        Ok(match self.operator {
            Operator::Is => equals(&self.value),
            Operator::IsNot => format!("({is_null} or not ({}))", equals(&self.value)),
            Operator::Less => compare("<"),
            Operator::LessOrEqual => compare("<="),
            Operator::Greater => compare(">"),
            Operator::GreaterOrEqual => compare(">="),
            Operator::Between => {
                let (from, to) = range(&self.value)
                    .ok_or("Write both ends of the range with two dots, such as 1 .. 10.")?;
                format!("{name} between {} and {}", literal(from), literal(to))
            }
            Operator::Contains => like(format!("%{text}%")),
            Operator::ContainsNot => {
                format!("({is_null} or not ({}))", like(format!("%{text}%")))
            }
            Operator::StartsWith => like(format!("{text}%")),
            Operator::EndsWith => like(format!("%{text}")),
            Operator::Matches => dialect.matches_regex(&printed(), &self.value),
            Operator::In | Operator::NotIn => {
                let values = list(&self.value);
                if values.is_empty() {
                    return Err("Write the values with commas between them.".into());
                }
                let found = match has_equality {
                    true => {
                        let values: Vec<_> = values.iter().map(|value| literal(value)).collect();
                        format!("{name} in ({})", values.join(", "))
                    }
                    false => {
                        let values: Vec<_> = values.iter().map(|value| equals(value)).collect();
                        format!("({})", values.join(" or "))
                    }
                };
                match self.operator {
                    Operator::In => found,
                    _ => format!("({is_null} or not ({found}))"),
                }
            }
            Operator::IsNull => is_null,
            Operator::IsNotNull => format!("not ({is_null})"),
        })
    }

    /// The same for a loaded value. Regular expressions are left to the
    /// server and find nothing here.
    pub fn matches(&self, category: TypeCategory, value: Option<&str>) -> bool {
        let Some(value) = value else {
            return matches!(
                self.operator,
                Operator::IsNull | Operator::IsNot | Operator::NotIn | Operator::ContainsNot
            );
        };
        let compare = |other: &str| {
            let (a, b) = (
                SortKey::new(category, value),
                SortKey::new(category, other.trim()),
            );
            // Something that isn't a number is neither less nor greater.
            (a.is_typed() == b.is_typed()).then(|| a.cmp(&b))
        };
        let equals = |other: &str| {
            value == other
                || (category == TypeCategory::Boolean && same_boolean(value, other))
                || (SortKey::new(category, value).is_typed()
                    && compare(other).is_some_and(std::cmp::Ordering::is_eq))
        };
        let lower = || (value.to_lowercase(), self.value.to_lowercase());
        match self.operator {
            Operator::Is => equals(&self.value),
            Operator::IsNot => !equals(&self.value),
            Operator::Less => compare(&self.value).is_some_and(std::cmp::Ordering::is_lt),
            Operator::LessOrEqual => compare(&self.value).is_some_and(std::cmp::Ordering::is_le),
            Operator::Greater => compare(&self.value).is_some_and(std::cmp::Ordering::is_gt),
            Operator::GreaterOrEqual => compare(&self.value).is_some_and(std::cmp::Ordering::is_ge),
            Operator::Between => range(&self.value).is_some_and(|(from, to)| {
                compare(from).is_some_and(std::cmp::Ordering::is_ge)
                    && compare(to).is_some_and(std::cmp::Ordering::is_le)
            }),
            Operator::Contains | Operator::ContainsNot => {
                let (value, other) = lower();
                value.contains(&other) == (self.operator == Operator::Contains)
            }
            Operator::StartsWith => {
                let (value, other) = lower();
                value.starts_with(&other)
            }
            Operator::EndsWith => {
                let (value, other) = lower();
                value.ends_with(&other)
            }
            Operator::In => list(&self.value).iter().any(|other| equals(other)),
            Operator::NotIn => !list(&self.value).iter().any(|other| equals(other)),
            Operator::IsNotNull => true,
            Operator::Matches | Operator::IsNull => false,
        }
    }
}

fn same_boolean(a: &str, b: &str) -> bool {
    let read = |text: &str| match text.to_ascii_lowercase().as_str() {
        "t" | "true" | "yes" | "on" | "1" => Some(true),
        "f" | "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    };
    read(a).is_some() && read(a) == read(b)
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        self.conditions.is_empty() && self.sql.trim().is_empty()
    }

    /// What goes after `where`, if anything. The error says what the user has
    /// to correct.
    pub fn where_sql(
        &self,
        columns: &[TableColumn],
        dialect: &dyn Dialect,
    ) -> Result<Option<String>, String> {
        let conditions = self.conditions.iter().map(|condition| {
            let column = columns
                .iter()
                .find(|column| column.name == condition.column);
            let column = column
                .ok_or_else(|| format!("There is no column “{}” any more.", condition.column))?;
            condition.sql(column, dialect)
        });
        let conditions = conditions.collect::<Result<Vec<_>, _>>()?;
        let mut parts = Vec::new();
        if self.any && conditions.len() > 1 {
            parts.push(format!("({})", conditions.join(" or ")));
        } else {
            parts.extend(conditions);
        }
        if !self.sql.trim().is_empty() {
            check_condition(&self.sql, dialect)?;
            // The line break ends a comment.
            parts.push(format!("({}\n)", self.sql.trim()));
        }
        Ok((!parts.is_empty()).then(|| parts.join("\n  and ")))
    }

    /// Whether a loaded row is shown. `cell` gives the category and value of
    /// a column, or `None` if it doesn't exist.
    pub fn matches<'a>(
        &self,
        cell: impl Fn(&str) -> Option<(TypeCategory, Option<&'a str>)>,
    ) -> bool {
        let mut matches = self.conditions.iter().map(|condition| {
            cell(&condition.column)
                .is_some_and(|(category, value)| condition.matches(category, value))
        });
        match self.any && !self.conditions.is_empty() {
            true => matches.any(|matches| matches),
            false => matches.all(|matches| matches),
        }
    }
}

/// Makes sure that text from the user is one condition and can't end the
/// statement around it.
pub fn check_condition(sql: &str, dialect: &dyn Dialect) -> Result<(), String> {
    let mut depth = 0;
    for token in tokens(sql, dialect.lex_rules()) {
        if !token.finished && token.kind != TokenKind::Comment {
            return Err("A quote isn't closed.".into());
        }
        match (token.kind, &sql[token.range]) {
            (TokenKind::Semicolon, _) => {
                return Err("A condition can't have a semicolon.".into());
            }
            (TokenKind::Comment, text) if text.starts_with("/*") && !token.finished => {
                return Err("A comment isn't closed.".into());
            }
            (TokenKind::Symbol, "(") => depth += 1,
            (TokenKind::Symbol, ")") => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            break;
        }
    }
    match depth {
        0 => Ok(()),
        _ => Err("The parentheses don't match.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::PostgresDialect;

    fn column(name: &str, type_name: &str) -> TableColumn {
        TableColumn {
            name: name.into(),
            type_name: type_name.into(),
            category: PostgresDialect.type_category(type_name),
        }
    }

    fn sql(type_name: &str, operator: Operator, value: &str) -> String {
        let condition = Condition::new("a", operator, value);
        condition
            .sql(&column("a", type_name), &PostgresDialect)
            .unwrap()
    }

    #[test]
    fn conditions_in_sql() {
        use Operator::*;
        for (type_name, operator, value, expected) in [
            ("integer", Is, "5", "\"a\" = 5"),
            ("integer", Is, "x' or 1", "\"a\" = 'x'' or 1'"),
            ("text", IsNot, "5", "(\"a\" is null or not (\"a\" = '5'))"),
            (
                "date",
                Between,
                "2026-01-01 .. 2026-02-01",
                "\"a\" between '2026-01-01' and '2026-02-01'",
            ),
            ("text", Contains, "50%_\\", r#""a" ilike E'%50\\%\\_\\\\%'"#),
            (
                "integer",
                StartsWith,
                "1",
                "pg_catalog.format('%s', \"a\") ilike '1%'",
            ),
            ("text", In, "a, \"b, c\"", "\"a\" in ('a', 'b, c')"),
            ("text", In, "'it''s',, x y ", "\"a\" in ('it''s', 'x y')"),
            (
                "integer",
                NotIn,
                "(1, 2)",
                "(\"a\" is null or not (\"a\" in (1, 2)))",
            ),
            ("json", Is, "{}", "pg_catalog.format('%s', \"a\") = '{}'"),
            ("text", IsNull, "", "\"a\" is null"),
        ] {
            assert_eq!(sql(type_name, operator, value), expected);
        }
        let error = Condition::new("a", Between, "5").sql(&column("a", "int4"), &PostgresDialect);
        assert!(error.is_err());
    }

    #[test]
    fn joins_conditions() {
        let columns = [column("a", "integer"), column("b", "text")];
        let mut filter = Filter {
            conditions: vec![
                Condition::new("a", Operator::Greater, "1"),
                Condition::cell("b", None),
            ],
            any: true,
            sql: "length(b) > 3 -- long".into(),
        };
        assert_eq!(
            filter
                .where_sql(&columns, &PostgresDialect)
                .unwrap()
                .unwrap(),
            "(\"a\" > 1 or \"b\" is null)\n  and (length(b) > 3 -- long\n)"
        );
        filter.conditions[0].column = "gone".into();
        assert!(filter.where_sql(&columns, &PostgresDialect).is_err());
        let none = Filter::default().where_sql(&columns, &PostgresDialect);
        assert_eq!(none, Ok(None));
    }

    #[test]
    fn user_conditions_stay_inside() {
        for sql in [
            "a = 1",
            "a in (select 1)",
            "a = ')'",
            "a = $$;$$",
            "a /* ; ) */ > 1",
        ] {
            assert_eq!(check_condition(sql, &PostgresDialect), Ok(()), "{sql}");
        }
        for sql in [
            "a = 1; drop table b",
            "a) or (b",
            "(a",
            "a = 'x",
            "a /* x",
            "\"a",
        ] {
            assert!(check_condition(sql, &PostgresDialect).is_err(), "{sql}");
        }
    }

    #[test]
    fn conditions_on_loaded_values() {
        use Operator::*;
        use TypeCategory::*;
        for (category, value, operator, other, expected) in [
            (Number, Some("10"), Greater, "9", true),
            (Number, Some("1.0"), Is, "1", true),
            (Number, Some("5"), Less, "x", false),
            (Text, Some("10"), Is, "10.0", false),
            (Text, Some("Žluť"), Contains, "ŽLU", true),
            (Text, Some("abc"), ContainsNot, "b", false),
            (Text, None, ContainsNot, "b", true),
            (Text, None, IsNot, "b", true),
            (Text, None, Is, "", false),
            (Boolean, Some("t"), Is, "true", true),
            (
                DateTime,
                Some("2026-01-31"),
                Between,
                "2026-01-01 .. 2026-02-01",
                true,
            ),
            (Number, Some("3"), In, "1, 2, 3", true),
            (Number, None, NotIn, "1", true),
            (Text, None, IsNull, "", true),
            (Text, Some(""), IsNotNull, "", true),
        ] {
            let condition = Condition::new("a", operator, other);
            assert_eq!(
                condition.matches(category, value),
                expected,
                "{value:?} {condition:?}"
            );
        }
    }
}
