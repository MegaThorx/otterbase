use std::ops::Range;

use super::Request;
use crate::{
    dialect::{Token, TokenKind, tokens},
    sql::analysis::{Analysis, Clause, Name, ScopeId, ScopeKind, analyze, unquote},
};

/// Where the cursor stands, and what fits there.
pub(super) struct Place {
    pub analysis: Analysis,
    pub scope: ScopeId,
    /// The start of the name that is being typed, without a quote.
    pub typed: String,
    pub quoted: bool,
    /// The names before it, as in `schema.table.`.
    pub qualifier: Vec<Name>,
    /// The name with its quotes, and nothing before it.
    pub replace: Range<usize>,
    /// The start of the first qualifier, or of the name.
    pub start: usize,
    pub wanted: Wanted,
    /// Something typed in upper case nearby.
    pub upper: bool,
    /// The text behind the cursor starts with a parenthesis.
    pub before_parenthesis: bool,
    /// A name or `as` follows, such as an alias that is there already.
    pub before_name: bool,
}

/// What kind of thing comes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wanted {
    /// The first word of a statement.
    Statement,
    /// A table to read, which can get an alias.
    Source {
        join: bool,
    },
    /// The table of a change or definition.
    Table,
    /// Something computed, or a column. The clause decides which keywords fit.
    Value(Clause),
    /// The condition directly after `on`.
    Condition,
    /// Columns that are assigned.
    TargetColumn {
        list: bool,
    },
    /// Columns both sides of a join have.
    SharedColumn,
    Type,
    /// The name of a schema and nothing else.
    Schema,
    /// Only a keyword fits, after what the clause has already.
    Keyword(Clause),
    /// In `over (…)`.
    Window,
    /// Anything, in statements that aren't understood well.
    Anything {
        columns: bool,
    },
}

impl Place {
    pub fn is_start(&self) -> bool {
        self.wanted == Wanted::Statement
    }

    /// The request must be about a single statement.
    pub fn find(request: &Request) -> Option<Self> {
        Self::find_in(request, true)
    }

    /// `repairs` is false for a text that had its quote closed already, so
    /// that this is tried once and not forever.
    fn find_in(request: &Request, repairs: bool) -> Option<Self> {
        let (sql, offset, dialect) = (request.sql, request.offset, request.dialect);
        let rules = dialect.lex_rules();
        let all: Vec<Token> = tokens(sql, rules).collect();
        // The token around the cursor or directly before it.
        let after = all.partition_point(|token| token.range.end < offset);
        let around = all[after..]
            .iter()
            .enumerate()
            .take_while(|(_, token)| token.range.start < offset)
            .map(|(ix, _)| after + ix)
            .last();
        // A quote was opened and not closed yet, so all quotes behind it seem to
        // be the wrong way round.
        let is_quoted = |token: &Token| token.kind == TokenKind::QuotedIdentifier;
        if let Some(open) = around.map(|ix| &all[ix]).filter(|token| is_quoted(token))
            && repairs
            && all
                .last()
                .is_some_and(|last| is_quoted(last) && !last.finished)
        {
            // What closes the quote that was opened.
            let quote = match sql.as_bytes()[open.range.start] {
                b'[' => ']',
                b'`' => '`',
                _ => '"',
            };
            let repaired = format!("{}{quote}{}", &sql[..offset], &sql[offset..]);
            let request = Request {
                sql: &repaired,
                ..*request
            };
            let mut place = Self::find_in(&request, false)?;
            place.replace.end = offset;
            return Some(place);
        }
        let mut before = all.partition_point(|token| token.range.start < offset);
        let mut replace = offset..offset;
        let (mut typed, mut quoted) = (String::new(), false);
        if let Some(token) = around.map(|ix| &all[ix]) {
            let inside = offset < token.range.end || !token.finished;
            match token.kind {
                TokenKind::Word => {
                    typed = sql[token.range.start..offset].to_owned();
                    replace = token.range.start..offset;
                    before = around?;
                }
                TokenKind::QuotedIdentifier if inside => {
                    typed = unquote(&sql[token.range.start..offset]);
                    quoted = true;
                    // Without an end it reaches too far.
                    let end = if token.finished {
                        token.range.end
                    } else {
                        offset
                    };
                    replace = token.range.start..end;
                    before = around?;
                }
                TokenKind::QuotedIdentifier | TokenKind::Number => return None,
                TokenKind::Comment
                    if inside
                        || !sql[token.range.clone()].starts_with("/*")
                            && !sql[..offset].ends_with('\n') =>
                {
                    return None;
                }
                TokenKind::String | TokenKind::Parameter if inside => return None,
                TokenKind::Parameter => return None,
                _ => {}
            }
        }
        let known: Vec<&Token> = all[..before]
            .iter()
            .filter(|token| token.kind != TokenKind::Comment)
            .collect();
        let text = |back: usize| {
            let token = known.len().checked_sub(back + 1).map(|ix| known[ix]);
            token.map_or("", |token| &sql[token.range.clone()])
        };
        // `:name`, `${name}`, and `$name`
        if (text(0) == ":" && text(1) != ":" && !text(1).ends_with(']'))
            && known
                .last()
                .is_some_and(|token| token.range.end == replace.start)
        {
            return None;
        }
        if matches!(text(0), "{" | "$") || (rules.mysql && text(0) == "@") {
            return None;
        }

        let mut qualifier = Vec::new();
        let mut start = replace.start;
        let mut names = 0;
        while text(names) == "." {
            let Some(token) = known.len().checked_sub(names + 2).map(|ix| known[ix]) else {
                break;
            };
            let name = sql[token.range.clone()].to_owned();
            let text = match token.kind {
                TokenKind::QuotedIdentifier => unquote(&name),
                TokenKind::Word => dialect.fold(&name),
                _ => break,
            };
            qualifier.insert(
                0,
                Name {
                    text,
                    quoted: token.kind == TokenKind::QuotedIdentifier,
                    range: token.range.clone(),
                },
            );
            start = token.range.start;
            names += 2;
        }
        if text(0) == "." && qualifier.is_empty() {
            return None;
        }

        let analysis = analyze(sql, 0..sql.len(), dialect);
        let scope = analysis.scope_at(offset);

        let words: Vec<String> = known
            .iter()
            .rev()
            .skip(names)
            .take(400)
            .map(|token| match token.kind {
                // So that no name or text is taken for a keyword.
                TokenKind::QuotedIdentifier => "\"".to_owned(),
                TokenKind::String => "'".to_owned(),
                _ => sql[token.range.clone()].to_ascii_lowercase(),
            })
            .collect();
        let value_before = known
            .len()
            .checked_sub(names + 1)
            .is_some_and(|ix| ends_value(known[ix], sql, &words, request));
        let wanted = wanted(&analysis, scope, start, &words, value_before);
        let wanted = match wanted {
            // `select a from t alias.` is nothing.
            Wanted::Keyword(clause) if !qualifier.is_empty() => Wanted::Value(clause),
            Wanted::Statement if !qualifier.is_empty() => Wanted::Anything { columns: true },
            wanted => wanted,
        };
        let next = all
            .iter()
            .find(|token| token.range.start >= replace.end.max(offset));
        let next_text = next.map_or("", |token| &sql[token.range.clone()]);
        let next_is_name = next.is_some_and(|token| match token.kind {
            TokenKind::QuotedIdentifier => true,
            TokenKind::Word => {
                next_text.eq_ignore_ascii_case("as")
                    || !dialect.keyword(next_text).is_some_and(|word| {
                        word.reserved || matches!(word.word, "set" | "values" | "by")
                    })
            }
            _ => false,
        });
        // Not a name that starts the next line.
        let same_line = next.is_some_and(|token| !sql[offset..token.range.start].contains('\n'));
        let upper = match typed.is_empty() {
            false => is_upper(&typed),
            true => known
                .iter()
                .rev()
                .map(|token| &sql[token.range.clone()])
                .find(|text| dialect.keyword(text).is_some_and(|word| word.reserved))
                .is_some_and(is_upper),
        };
        Some(Self {
            scope,
            typed,
            quoted,
            qualifier,
            start,
            wanted,
            upper,
            before_parenthesis: sql[replace.end..].starts_with('('),
            before_name: next_is_name && same_line,
            replace,
            analysis,
        })
    }
}

fn is_upper(text: &str) -> bool {
    text.chars().any(char::is_uppercase) && !text.chars().any(char::is_lowercase)
}

/// Whether a token ends a value, so that an operator or keyword follows.
fn ends_value(token: &Token, sql: &str, words: &[String], request: &Request) -> bool {
    let text = &sql[token.range.clone()];
    match token.kind {
        TokenKind::QuotedIdentifier
        | TokenKind::String
        | TokenKind::Number
        | TokenKind::Parameter => true,
        TokenKind::Word => {
            let word = text.to_ascii_lowercase();
            let keyword = request.dialect.keyword(&word);
            let is_value = matches!(
                word.as_str(),
                "null" | "true" | "false" | "end" | "current_date" | "current_timestamp"
            );
            is_value
                || words.get(1).is_some_and(|before| before == ".")
                || !keyword.is_some_and(|keyword| {
                    keyword.reserved
                        || matches!(
                            keyword.word,
                            "by" | "between"
                                | "set"
                                | "values"
                                | "insert"
                                | "update"
                                | "delete"
                                | "escape"
                                | "recursive"
                                | "over"
                                | "exists"
                                | "filter"
                        )
                })
        }
        TokenKind::Symbol => match text {
            ")" | "]" | "}" => true,
            // `count(*)` is handled by the parenthesis; this is `select *`.
            "*" => matches!(
                words.get(1).map(String::as_str),
                Some("select" | "," | "." | "returning" | "distinct" | "all")
            ),
            _ => false,
        },
        _ => false,
    }
}

fn wanted(
    analysis: &Analysis,
    id: ScopeId,
    start: usize,
    words: &[String],
    value_before: bool,
) -> Wanted {
    let word = |back: usize| words.get(back).map_or("", String::as_str);
    let last = word(0);
    if words.is_empty() {
        return Wanted::Statement;
    }
    if last == ":" && word(1) == ":" {
        return Wanted::Type;
    }
    if last == "as" && opens(words).is_some_and(|at| word(at + 1) == "cast") {
        return Wanted::Type;
    }
    if last == "(" && word(1) == "as" {
        // The query of a `with` or a view.
        return Wanted::Statement;
    }
    let group = opens(words);
    if group.is_some_and(|at| matches!(word(at + 1), "over")) && !value_before {
        return match last {
            "by" | "," => Wanted::Value(Clause::OrderBy),
            _ => Wanted::Window,
        };
    }
    let scope = analysis.scope(id);
    // The last clause that started before the name.
    let clause = scope.clause_at(start).map(|span| span.clause);
    let Some(clause) = clause else {
        return match last {
            "(" | ")" => Wanted::Value(Clause::Select),
            _ => Wanted::Statement,
        };
    };
    if group.is_some_and(|at| matches!(word(at + 1), "over")) {
        return Wanted::Window;
    }
    let is_source = || Wanted::Source {
        join: matches!(last, "join" | "straight_join") || (last == "lateral" && word(1) == "join"),
    };
    match clause {
        Clause::From => match last {
            "from" | "join" | "straight_join" | "," | "lateral" | "only" | "using" => is_source(),
            "(" => match word(1) {
                "from" | "join" | "," | "lateral" | "using" | "(" => is_source(),
                _ => Wanted::Value(clause),
            },
            // Inside the arguments of a function.
            _ if group.is_some() && scope.kind == ScopeKind::Select && !value_before => {
                Wanted::Value(clause)
            }
            "as" => Wanted::Keyword(Clause::Other),
            _ => Wanted::Keyword(clause),
        },
        Clause::Into | Clause::Target => match last {
            "into" | "update" | "from" | "only" => Wanted::Table,
            "join" | "straight_join" => is_source(),
            _ => Wanted::Keyword(clause),
        },
        Clause::InsertColumns => match last {
            "(" => Wanted::TargetColumn { list: true },
            "," => Wanted::TargetColumn { list: false },
            _ => Wanted::Keyword(Clause::Into),
        },
        Clause::Set => {
            let in_list = group.is_some_and(|at| matches!(word(at + 1), "set" | ","));
            match last {
                "set" | "update" => Wanted::TargetColumn { list: false },
                "," if group.is_none() || in_list => Wanted::TargetColumn { list: false },
                "(" if in_list => Wanted::TargetColumn { list: false },
                _ if value_before => Wanted::Keyword(clause),
                _ => Wanted::Value(clause),
            }
        }
        Clause::OnConflict => match last {
            "(" | "," => Wanted::TargetColumn { list: false },
            _ => Wanted::Keyword(clause),
        },
        Clause::Using => match last {
            "(" | "," => Wanted::SharedColumn,
            _ => Wanted::Keyword(Clause::On),
        },
        Clause::On if last == "on" => Wanted::Condition,
        Clause::With => match last {
            "with" | "recursive" | "," => Wanted::Keyword(clause),
            "(" => Wanted::Statement,
            _ => Wanted::Keyword(clause),
        },
        Clause::Other => match last {
            _ if scope.kind == ScopeKind::Select => Wanted::Keyword(clause),
            "use" if words.len() == 1 => Wanted::Schema,
            "describe" | "desc" if words.len() == 1 => Wanted::Table,
            // In the body of a routine.
            ";" | "begin" | "then" | "else" | "loop"
                if words.last().is_some_and(|word| word == "create")
                    && words.iter().any(|word| word == "begin") =>
            {
                Wanted::Statement
            }
            "table" | "view" | "references" | "truncate" | "copy" | "vacuum" | "analyze"
            | "inherits" => Wanted::Table,
            "exists" | "only" if words.iter().any(|word| word == "table" || word == "view") => {
                Wanted::Table
            }
            "on" if words.iter().any(|word| {
                matches!(
                    word.as_str(),
                    "index" | "trigger" | "policy" | "grant" | "revoke"
                )
            }) =>
            {
                Wanted::Table
            }
            "explain" | "do" => Wanted::Statement,
            ")" if words.last().is_some_and(|word| word == "explain") => Wanted::Statement,
            _ => Wanted::Anything {
                columns: !scope.sources.is_empty(),
            },
        },
        _ if value_before => Wanted::Keyword(clause),
        _ => Wanted::Value(clause),
    }
}

/// How far back the parenthesis is that is still open.
fn opens(words: &[String]) -> Option<usize> {
    let mut depth = 0;
    words.iter().position(|word| {
        match word.as_str() {
            ")" => depth += 1,
            "(" if depth == 0 => return true,
            "(" => depth -= 1,
            _ => {}
        }
        false
    })
}
