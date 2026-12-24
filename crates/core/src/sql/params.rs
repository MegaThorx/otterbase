//! Placeholders like `:name`, `${name}`, and `$1` that the user fills in
//! before a statement runs.
//!
//! The values become part of the text, since statements run through a protocol
//! without parameters. Everything but [`Value::Sql`] is written as a literal
//! that can't be anything else.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::dialect::{Dialect, Token, TokenKind, tokens};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parameter {
    /// `name` for both `:name` and `${name}`, and `$1` with its sign.
    pub name: String,
    /// Every place where it is used, in bytes.
    pub ranges: Vec<Range<usize>>,
}

/// What to put in place of a parameter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "text")]
pub enum Value {
    /// As a quoted literal, which databases convert to whatever type is
    /// needed there.
    Text(String),
    Number(String),
    Boolean(bool),
    #[default]
    Null,
    /// Any piece of SQL, exactly as it is.
    Sql(String),
}

/// A text with its parameters filled in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filled {
    pub sql: String,
    /// Each replaced range, and where its value stands now.
    replaced: Vec<(Range<usize>, Range<usize>)>,
}

/// The parameters of a text in the order of their first use. Leaves out what
/// only looks like one: casts (`a::int`), slices (`a[1:n]`), anything in
/// strings, quoted names, and comments, and `$1` where the statement declares
/// it itself.
pub fn parameters(sql: &str, dialect: &dyn Dialect) -> Vec<Parameter> {
    let tokens: Vec<Token> = tokens(sql, dialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let text = |ix: usize| {
        tokens
            .get(ix)
            .map_or("", |token: &Token| &sql[token.range.clone()])
    };
    // Nothing between a token and the next one.
    let touches = |ix: usize| {
        tokens
            .get(ix + 1)
            .is_some_and(|next| next.range.start == tokens[ix].range.end)
    };
    let mut found: Vec<Parameter> = Vec::new();
    let mut add = |name: &str, range: Range<usize>| {
        match found.iter_mut().find(|other| other.name == name) {
            Some(parameter) => parameter.ranges.push(range),
            None => found.push(Parameter {
                name: name.to_owned(),
                ranges: vec![range],
            }),
        };
    };
    // Whether each open bracket belongs to `array[…]`, not to a subscript.
    let mut brackets: Vec<bool> = Vec::new();
    let mut declares = false;
    let mut at_start = true;
    let mut ix = 0;
    while ix < tokens.len() {
        let token = &tokens[ix];
        if std::mem::take(&mut at_start) {
            declares = ["create", "prepare"]
                .iter()
                .any(|word| text(ix).eq_ignore_ascii_case(word));
        }
        match token.kind {
            TokenKind::Semicolon => {
                at_start = true;
                brackets.clear();
            }
            TokenKind::Parameter if !declares => add(text(ix), token.range.clone()),
            TokenKind::Symbol => match text(ix) {
                "[" => {
                    let before = ix.checked_sub(1).map_or("", text);
                    // Inner brackets of `array[[1, 2], [3, 4]]` are lists too.
                    let in_list = matches!(before, "[" | ",") && brackets.last() == Some(&true);
                    brackets.push(before.eq_ignore_ascii_case("array") || in_list);
                }
                "]" => {
                    brackets.pop();
                }
                ":" => {
                    let is_cast = text(ix + 1) == ":" || (ix > 0 && text(ix - 1) == ":");
                    let is_slice = brackets.last() == Some(&false);
                    let named = tokens
                        .get(ix + 1)
                        .is_some_and(|next| next.kind == TokenKind::Word);
                    // `again: loop`
                    let is_label = dialect.lex_rules().mysql
                        && ix > 0
                        && tokens[ix - 1].kind == TokenKind::Word
                        && touches(ix - 1)
                        && ["begin", "loop", "repeat", "while"]
                            .iter()
                            .any(|word| text(ix + 1).eq_ignore_ascii_case(word));
                    if named && touches(ix) && !is_cast && !is_slice && !is_label {
                        ix += 1;
                        add(text(ix), token.range.start..tokens[ix].range.end);
                    }
                }
                "$" if text(ix + 1) == "{" && touches(ix) => {
                    let start = token.range.start;
                    if let Some(length) = sql[start..].find(['}', '\n'])
                        && sql[start + length..].starts_with('}')
                    {
                        let end = start + length + 1;
                        let name = sql[start + 2..end - 1].trim();
                        if !name.is_empty() {
                            add(name, start..end);
                        }
                        while tokens
                            .get(ix + 1)
                            .is_some_and(|next| next.range.start < end)
                        {
                            ix += 1;
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
        ix += 1;
    }
    found
}

impl Value {
    /// How it is written in SQL. The error says what is wrong with it.
    pub fn sql(&self, dialect: &dyn Dialect) -> Result<String, &'static str> {
        match self {
            Self::Text(text) if text.contains('\0') => Err("Text can't contain a zero byte."),
            Self::Text(text) => Ok(dialect.quote_literal(text)),
            Self::Number(text) => {
                let text = text.trim();
                match is_number(text) {
                    // So that `a -:b` doesn't become a comment.
                    true if text.starts_with(['-', '+']) => Ok(format!("({text})")),
                    true => Ok(text.to_owned()),
                    false => Err("This isn't a number."),
                }
            }
            Self::Boolean(value) => Ok(value.to_string()),
            Self::Null => Ok("null".to_owned()),
            Self::Sql(text) if text.trim().is_empty() => Err("Enter some SQL."),
            Self::Sql(text) => Ok(text.clone()),
        }
    }
}

/// `12`, `-1.5`, `.5e-3`
fn is_number(text: &str) -> bool {
    let text = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (number, exponent) = match text.split_once(['e', 'E']) {
        Some((number, exponent)) => (number, Some(exponent)),
        None => (text, None),
    };
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let exponent_fits = exponent.is_none_or(|text| {
        let text = text.strip_prefix(['-', '+']).unwrap_or(text);
        !text.is_empty() && digits(text)
    });
    digits(whole) && digits(fraction) && !(whole.is_empty() && fraction.is_empty()) && exponent_fits
}

/// Puts the values in place of the parameters. The error names the parameter
/// that can't be filled in, and why. Those without a value stay as they are.
pub fn fill(
    sql: &str,
    values: &[(Parameter, Value)],
    dialect: &dyn Dialect,
) -> Result<Filled, (String, &'static str)> {
    let mut places = Vec::new();
    for (parameter, value) in values {
        let value = value
            .sql(dialect)
            .map_err(|error| (parameter.name.clone(), error))?;
        places.extend(
            parameter
                .ranges
                .iter()
                .map(|range| (range.clone(), value.clone())),
        );
    }
    places.sort_by_key(|(range, _)| range.start);
    let mut filled = Filled::default();
    let mut from = 0;
    let joins = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '\'' | '"');
    for (range, value) in places {
        filled.sql.push_str(&sql[from..range.start]);
        let start = filled.sql.len();
        // `e:a` must not become an escape string, nor `'a':b` one text.
        if filled.sql.ends_with(joins) && value.starts_with(joins) {
            filled.sql.push(' ');
        }
        filled.sql.push_str(&value);
        if value.ends_with(joins) && sql[range.end..].starts_with(joins) {
            filled.sql.push(' ');
        }
        from = range.end;
        filled.replaced.push((range, start..filled.sql.len()));
    }
    filled.sql.push_str(&sql[from..]);
    Ok(filled)
}

impl Filled {
    /// A text without parameters.
    pub fn plain(sql: String) -> Self {
        Self {
            sql,
            replaced: Vec::new(),
        }
    }

    /// Where a position stood in the text with the parameters. Anything inside
    /// a value leads to its parameter.
    pub fn original(&self, offset: usize) -> usize {
        let before = self.replaced.iter().rfind(|(_, now)| now.start <= offset);
        match before {
            Some((was, now)) if offset < now.end => was.start,
            Some((was, now)) => was.end + (offset - now.end),
            None => offset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::PostgresDialect;

    fn names(sql: &str) -> Vec<String> {
        let found = parameters(sql, &PostgresDialect);
        for parameter in &found {
            for range in &parameter.ranges {
                assert!(sql[range.clone()].contains(&parameter.name), "{sql}");
            }
        }
        found.into_iter().map(|parameter| parameter.name).collect()
    }

    #[test]
    fn finds_every_kind_once() {
        assert_eq!(
            names("select :a, ${b c}, $1, :a, ${ a } from t where x=:d and y = any(array[:e, :f])"),
            ["a", "b c", "$1", "d", "e", "f"]
        );
        assert_eq!(names("select 'é🦦', :é"), ["é"]);
    }

    #[test]
    fn is_not_fooled() {
        for sql in [
            "select a::int, a :: int, a::\"T\"",
            "select a[1:n], a[:n], a[m:n], a[m:], (b)[1:c]",
            "select ':a', '${b}', $$ :c $1 $$, $x$ ${d} $x$, E'\\':e'",
            "select 1 -- :a\n /* ${b} $1 */",
            "select \":a\", \"${b}\"",
            "do $$ begin a := b; end $$",
            "call p(a := 1), f(x => 2)",
            "select a : b, ${}, ${unfinished\n}",
            "prepare p as select $1",
            "create function f(int) returns int return $1 + 1",
        ] {
            assert_eq!(names(sql), [""; 0], "{sql}");
        }
        assert_eq!(names("prepare p as select $1; select $2"), ["$2"]);
        assert_eq!(names("select :a::int"), ["a"]);
    }

    fn filled(sql: &str, value: &Value) -> Result<Filled, (String, &'static str)> {
        let values: Vec<_> = parameters(sql, &PostgresDialect)
            .into_iter()
            .map(|parameter| (parameter, value.clone()))
            .collect();
        fill(sql, &values, &PostgresDialect)
    }

    #[test]
    fn values_stay_single_literals() {
        let kinds = |sql: &str| -> Vec<TokenKind> {
            tokens(sql, PostgresDialect.lex_rules())
                .map(|token| token.kind)
                .collect()
        };
        for text in [
            "",
            "a",
            "it's",
            "\\",
            "\\'; drop table t; --",
            "'",
            "''",
            "$$",
            "/*",
            "é🦦",
            "\n",
            "\\\\'",
        ] {
            for sql in [
                "select :a",
                "select e:a",
                "select 'x':a",
                "select :a'x'",
                "select x:a",
                "select -:a::int",
            ] {
                let out = filled(sql, &Value::Text(text.into())).unwrap();
                let expected = filled(sql, &Value::Text("x".into())).unwrap();
                assert_eq!(kinds(&out.sql), kinds(&expected.sql), "{}", out.sql);
            }
        }
        assert_eq!(
            filled("select :a", &Value::Text("it's".into()))
                .unwrap()
                .sql,
            "select 'it''s'"
        );
    }

    #[test]
    fn numbers_are_checked() {
        for text in ["1", "-1.5", ".5", "5.", "1e10", "+2E-3", " 7 "] {
            assert!(
                Value::Number(text.into()).sql(&PostgresDialect).is_ok(),
                "{text}"
            );
        }
        for text in ["", "-", ".", "1e", "1; drop", "--1", "1 2", "0x1", "e5"] {
            assert!(
                Value::Number(text.into()).sql(&PostgresDialect).is_err(),
                "{text}"
            );
        }
        assert_eq!(
            filled("a -:b", &Value::Number("-5".into())).unwrap().sql,
            "a -(-5)"
        );
    }

    #[test]
    fn positions_lead_back() {
        let out = filled("a :b c ${d}!", &Value::Text("long text".into())).unwrap();
        assert_eq!(out.sql, "a 'long text' c 'long text'!");
        let back = |text: &str| out.original(out.sql.find(text).unwrap());
        assert_eq!(back("a"), 0);
        assert_eq!(back("text"), 2);
        assert_eq!(back(" c"), 4);
        assert_eq!(back("!"), 11);
        assert_eq!(Filled::default().original(7), 7);
    }

    #[test]
    fn raw_text_is_left_alone() {
        assert_eq!(
            filled("select * from ${t}", &Value::Sql("a.b".into()))
                .unwrap()
                .sql,
            "select * from a.b"
        );
        assert!(filled(":a", &Value::Sql(" ".into())).is_err());
    }
}
