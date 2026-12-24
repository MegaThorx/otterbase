//! What simple check constraints allow.

/// One condition that a value has to meet.
#[derive(Debug, Clone, PartialEq)]
pub enum Rule {
    /// At least this, or more than it.
    Above {
        limit: f64,
        included: bool,
    },
    Below {
        limit: f64,
        included: bool,
    },
    OneOf(Vec<String>),
    Length {
        min: u16,
        max: u16,
    },
    Matches(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Name(String),
    Text(String),
    Number(f64),
    Sign(String),
}

/// Reads conditions such as `CHECK ((a > 0) AND (a <= 5))`. What it doesn't
/// understand is left out, and the server has the last word anyway.
pub fn rules(definition: &str) -> Vec<(String, Rule)> {
    let parts = spread(parts(definition));
    let is = |part: &Part, word: &str| match part {
        Part::Name(name) => name.eq_ignore_ascii_case(word),
        _ => false,
    };
    if parts
        .iter()
        .any(|part| ["OR", "NOT", "CASE"].iter().any(|word| is(part, word)))
    {
        return Vec::new();
    }
    let clauses = parts.split(|part| is(part, "AND"));
    clauses.filter_map(rule).collect()
}

/// Turns `a between 1 and 5` into `a >= 1 and a <= 5`.
fn spread(parts: Vec<Part>) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::with_capacity(parts.len());
    let mut upper = None;
    for part in parts {
        match (&part, &upper) {
            (Part::Name(word), _) if word == "between" => {
                upper = out.last().cloned();
                out.push(Part::Sign(">=".into()));
            }
            (Part::Name(word), Some(_)) if word == "and" => {
                out.push(part);
                out.extend(upper.take());
                out.push(Part::Sign("<=".into()));
            }
            _ => out.push(part),
        }
    }
    out
}

fn rule(clause: &[Part]) -> Option<(String, Rule)> {
    use Part::{Name, Number, Sign, Text};
    let choices = |items: &[Part]| {
        let items = items.iter().filter_map(|item| match item {
            Text(text) => Some(text.clone()),
            Number(number) => Some(number.to_string()),
            _ => None,
        });
        Rule::OneOf(items.collect())
    };
    let number = |part: &Part| match part {
        Number(number) => Some(*number),
        Text(text) => text.parse().ok(),
        _ => None,
    };
    match clause {
        [
            Name(name),
            Sign(sign),
            Name(any),
            Name(array),
            Sign(open),
            items @ ..,
        ] if sign == "=" && any == "ANY" && array == "ARRAY" && open == "[" => {
            Some((name.clone(), choices(items)))
        }
        [Name(name), Name(word), items @ ..] if word == "in" => {
            Some((name.clone(), choices(items)))
        }
        [Name(function), Name(name), Sign(comma), Text(regex)]
            if function == "regexp_like" && comma == "," =>
        {
            Some((name.clone(), Rule::Matches(regex.clone())))
        }
        [Name(name), Name(word), Text(regex)] if word == "regexp" => {
            Some((name.clone(), Rule::Matches(regex.clone())))
        }
        [Name(function), Name(name), Sign(sign), limit]
            if ["length", "char_length", "character_length"].contains(&function.as_str()) =>
        {
            let limit = number(limit)?.clamp(0.0, 60_000.0) as u16;
            let (min, max) = match sign.as_str() {
                "=" => (limit, limit),
                ">=" => (limit, u16::MAX),
                ">" => (limit + 1, u16::MAX),
                "<=" => (0, limit),
                "<" => (0, limit.saturating_sub(1)),
                _ => return None,
            };
            Some((name.clone(), Rule::Length { min, max }))
        }
        [Name(name), Sign(sign), Text(regex)] if sign == "~" => {
            Some((name.clone(), Rule::Matches(regex.clone())))
        }
        [Name(name), Sign(sign), limit] => {
            let limit = number(limit)?;
            let included = sign.ends_with('=');
            let rule = match sign.as_str() {
                ">" | ">=" => Rule::Above { limit, included },
                "<" | "<=" => Rule::Below { limit, included },
                _ => return None,
            };
            Some((name.clone(), rule))
        }
        _ => None,
    }
}

/// The definition without parentheses and casts.
fn parts(definition: &str) -> Vec<Part> {
    let text = definition.strip_prefix("CHECK").unwrap_or(definition);
    // MySQL's way to write names comes with its own way to write texts.
    let has_escapes = text.contains('`');
    let mut parts = Vec::new();
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let length = |fits: fn(char) -> bool| rest.find(|c| !fits(c)).unwrap_or(rest.len());
        match first {
            '\'' | '"' | '`' => {
                let mut inner = String::new();
                let mut chars = rest[1..].char_indices().peekable();
                let mut end = rest.len();
                while let Some((at, c)) = chars.next() {
                    if c == '\\' && has_escapes && first == '\'' {
                        inner.extend(chars.next().map(|(_, escaped)| escaped));
                        continue;
                    }
                    let mut is_doubled = || chars.next_if(|(_, next)| *next == first).is_some();
                    if c != first || is_doubled() {
                        inner.push(c);
                    } else {
                        end = at + 2;
                        break;
                    }
                }
                parts.push(match first {
                    '"' | '`' => Part::Name(inner),
                    _ => Part::Text(inner),
                });
                rest = &rest[end..];
            }
            '0'..='9' => {
                let end = length(|c| c.is_ascii_digit() || c == '.');
                parts.extend(rest[..end].parse().ok().map(Part::Number));
                rest = &rest[end..];
            }
            c if c.is_alphabetic() || c == '_' => {
                let end = length(|c| c.is_alphanumeric() || c == '_' || c == '$');
                let word = &rest[..end];
                rest = &rest[end..];
                // The `_utf8mb4` in `_utf8mb4'text'`.
                if !(word.starts_with('_') && rest.starts_with('\'')) {
                    parts.push(Part::Name(word.to_owned()));
                }
            }
            ':' if rest.starts_with("::") => rest = after_cast(&rest[2..]),
            '(' | ')' => rest = &rest[1..],
            c if c.is_whitespace() => rest = rest.trim_start(),
            '<' | '>' | '=' | '~' | '!' | '*' => {
                let end = length(|c| "<>=~!*".contains(c));
                parts.push(Part::Sign(rest[..end].to_owned()));
                rest = &rest[end..];
            }
            c => {
                parts.push(Part::Sign(c.into()));
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    parts
}

fn after_cast(text: &str) -> &str {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '"');
    let mut rest = text.trim_start_matches(word);
    for more in [
        " varying",
        " precision",
        " without time zone",
        " with time zone",
    ] {
        rest = rest.strip_prefix(more).unwrap_or(rest);
    }
    if rest.starts_with('(') {
        rest = rest.find(')').map_or("", |end| &rest[end + 1..]);
    }
    rest.strip_prefix("[]").unwrap_or(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_server_writes() {
        let above = |limit, included| Rule::Above { limit, included };
        let below = |limit, included| Rule::Below { limit, included };
        let one = |text: &str| rules(text).pop();
        let of = |name: &str, rule: Rule| Some((name.to_owned(), rule));
        assert_eq!(
            one("CHECK ((price > (0)::numeric))"),
            of("price", above(0.0, false))
        );
        assert_eq!(
            one("CHECK ((t >= ('-5'::integer)::double precision))"),
            of("t", above(-5.0, true))
        );
        assert_eq!(
            rules("CHECK (((\"A b\" >= 1) AND (\"A b\" <= 5)))"),
            [
                ("A b".to_owned(), above(1.0, true)),
                ("A b".to_owned(), below(5.0, true))
            ]
        );
        let list = "CHECK (((status)::text = ANY ((ARRAY['new'::character varying, \
                    'it''s'::character varying])::text[])))";
        let items = ["new", "it's"].map(str::to_owned).to_vec();
        assert_eq!(one(list), of("status", Rule::OneOf(items)));
        assert_eq!(
            one("CHECK ((char_length((code)::text) = 3))"),
            of("code", Rule::Length { min: 3, max: 3 })
        );
        assert_eq!(
            one("CHECK (((code)::text ~ '^[A-Z]{2}$'::text))"),
            of("code", Rule::Matches("^[A-Z]{2}$".into()))
        );
        assert_eq!(rules("CHECK (((a > 0) OR (b > 0)))"), []);
        // MySQL and MariaDB.
        assert_eq!(
            rules("CHECK ((`A b` between 1 and 5) and (`c` > 0))"),
            [
                ("A b".to_owned(), above(1.0, true)),
                ("A b".to_owned(), below(5.0, true)),
                ("c".to_owned(), above(0.0, false))
            ]
        );
        let items = ["new", "it's"].map(str::to_owned).to_vec();
        for list in [
            r"CHECK ((`status` in (_utf8mb4'new',_utf8mb4'it\'s')))",
            r"CHECK (`status` in ('new','it\'s'))",
        ] {
            assert_eq!(one(list), of("status", Rule::OneOf(items.clone())));
        }
        for regex in [
            r"CHECK (regexp_like(`code`,_utf8mb4'^\\d$'))",
            r"CHECK (`code` regexp '^\\d$')",
        ] {
            assert_eq!(one(regex), of("code", Rule::Matches(r"^\d$".into())));
        }
        assert_eq!(rules("CHECK ((`f` <> 3) or (`f` is null))"), []);
        assert_eq!(rules("CHECK ((ends > starts))"), []);
    }
}
