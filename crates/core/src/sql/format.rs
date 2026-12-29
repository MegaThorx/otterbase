//! Lays out SQL. Only white space and the case of keywords ever change, and
//! that is checked at the end by reading the result again.

use std::{collections::VecDeque, ops::Range};

use serde::{Deserialize, Serialize};

use crate::{
    TypeCategory,
    dialect::{Dialect, LexRules, Token, TokenKind, tokens},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatOptions {
    pub keywords: KeywordCase,
    /// Spaces per level.
    pub indent: usize,
    /// Lists and conditions longer than this are broken into lines.
    pub width: usize,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            keywords: KeywordCase::Keep,
            indent: 4,
            width: 80,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeywordCase {
    #[default]
    Keep,
    Upper,
    Lower,
}

/// The same SQL in a tidy layout, or `None` if it can't be laid out without a
/// doubt about its meaning, for example because a string isn't closed.
///
/// Queries and changes of rows get a layout of their own, and so do the columns
/// of `create table`. In other statements only the case of keywords changes.
pub fn format(sql: &str, dialect: &dyn Dialect, options: &FormatOptions) -> Option<String> {
    let rules = dialect.lex_rules();
    let all: Vec<Token> = tokens(sql, rules).collect();
    if all.iter().any(|token| !token.finished) {
        return None;
    }
    let source = Source { sql, dialect };
    let mut out = String::new();
    let mut from = 0;
    for statement in dialect.split(sql) {
        let to = from + all[from..].partition_point(|token| token.range.end <= statement.end);
        // Semicolons that end nothing belong to the text between statements.
        let mark = sql[statement.range.end..statement.end].trim();
        if !matches!(mark, "" | ";") {
            // Behind `delimiter //`, which tidying could tear apart.
            let start = all.get(from).map_or(to, |token| token.range.start);
            source.new_line(&mut out, &all[from]);
            out.push_str(&sql[start..statement.end]);
            from = all.partition_point(|token| token.range.start < statement.end);
            continue;
        }
        let first =
            from + all[from..to].partition_point(|token| token.range.start < statement.body.start);
        separate(&mut out, &source, &all[from..first]);
        source.new_line(&mut out, &all[first]);
        out.push_str(&source.statement(&all[first..to], options));
        from = to;
    }
    separate(&mut out, &source, &all[from..]);
    if sql.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    same_meaning(sql, &out, dialect).then_some(out)
}

/// Whether both texts consist of the same tokens, apart from the case of
/// keywords. White space counts where it matters: inside operators, in
/// placeholders, and between strings, which a line break joins into one.
pub fn same_meaning(a: &str, b: &str, dialect: &dyn Dialect) -> bool {
    let rules = dialect.lex_rules();
    let (mut left, mut right) = (lexemes(a, rules), lexemes(b, rules));
    let mut previous: Option<(Token, Token)> = None;
    loop {
        let (one, two) = match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(one), Some(two)) => (one, two),
            _ => return false,
        };
        let (text, other) = (&a[one.range.clone()], &b[two.range.clone()]);
        let same_text = text == other
            || (one.kind == TokenKind::Word
                && text.eq_ignore_ascii_case(other)
                && dialect.keyword(text).is_some());
        if one.kind != two.kind || one.finished != two.finished || !same_text {
            return false;
        }
        if let Some((before, before_other)) = &previous {
            let gap = &a[before.range.end..one.range.start];
            let other_gap = &b[before_other.range.end..two.range.start];
            if gap.is_empty() != other_gap.is_empty()
                && gap_matters(&a[before.range.clone()], text, before.kind, one.kind)
            {
                return false;
            }
            let joins = |gap: &str| gap.contains(['\n', '\r']);
            if before.kind == TokenKind::String
                && one.kind == TokenKind::String
                && joins(gap) != joins(other_gap)
            {
                return false;
            }
        }
        // A comment between two strings doesn't keep them apart.
        previous = Some((one, two));
    }
}

fn is_operator(text: &str) -> bool {
    matches!(
        text,
        "+" | "-"
            | "*"
            | "/"
            | "<"
            | ">"
            | "="
            | "~"
            | "!"
            | "@"
            | "#"
            | "%"
            | "^"
            | "&"
            | "|"
            | "`"
            | "?"
    )
}

/// The tokens, with the characters of each operator joined.
fn lexemes<'a>(sql: &'a str, rules: &'a LexRules) -> impl Iterator<Item = Token> + 'a {
    let mut tokens = tokens(sql, rules).peekable();
    let mut waiting: VecDeque<Token> = VecDeque::new();
    std::iter::from_fn(move || {
        if let Some(token) = waiting.pop_front() {
            return Some(token);
        }
        let mut token = tokens.next()?;
        if !is_operator(&sql[token.range.clone()]) {
            return Some(token);
        }
        while let Some(next) = tokens.next_if(|next| {
            next.range.start == token.range.end && is_operator(&sql[next.range.clone()])
        }) {
            token.range.end = next.range.end;
        }
        let start = token.range.start;
        let length = operator_length(&sql[token.range.clone()], rules);
        for sign in start + length..token.range.end {
            waiting.push_back(Token {
                range: sign..sign + 1,
                ..token.clone()
            });
        }
        token.range.end = start + length;
        Some(token)
    })
}

/// How much of a row of operator characters is the first operator. As in
/// Postgres, signs at the end belong to what follows, unless the operator has
/// one of the characters that no standard operator has.
fn operator_length(text: &str, rules: &LexRules) -> usize {
    if rules.mysql {
        // These are all there are.
        let long = [
            "->>", "<=>", "->", "<=", ">=", "<>", "!=", "<<", ">>", "&&", "||",
        ];
        let found = long.iter().find(|operator| text.starts_with(**operator));
        return found.map_or(1, |operator| operator.len());
    }
    let signs = text.trim_end_matches(['+', '-']);
    match signs.is_empty() || text.contains(['~', '!', '@', '#', '%', '^', '&', '|', '`', '?']) {
        true if signs.is_empty() => 1,
        true => text.len(),
        false => signs.len(),
    }
}

/// Whether two tokens mean something else with a space between them.
fn gap_matters(left: &str, right: &str, left_kind: TokenKind, right_kind: TokenKind) -> bool {
    let symbols = left_kind == TokenKind::Symbol && right_kind == TokenKind::Symbol;
    (symbols && matches!((left, right), (":", ":" | "=") | (".", ".")))
        || matches!(left, "$" | "{" | ":")
        || right == "}"
        || (left == "@" && right_kind == TokenKind::Word)
        || left == "."
        || right == "."
}

/// Writes comments and stray semicolons that stand between statements.
fn separate(out: &mut String, source: &Source, between: &[Token]) {
    if let [first, .., last] = between
        && between.iter().any(|token| token.kind == TokenKind::Word)
    {
        // A line like `delimiter //`.
        source.new_line(out, first);
        out.push_str(&source.sql[first.range.start..last.range.end]);
        return;
    }
    for token in between {
        source.new_line(out, token);
        out.push_str(source.text(token));
    }
}

struct Source<'a> {
    sql: &'a str,
    dialect: &'a dyn Dialect,
}

impl<'a> Source<'a> {
    fn text(&self, token: &Token) -> &'a str {
        &self.sql[token.range.clone()]
    }

    fn lines_before(&self, token: &Token) -> usize {
        let before = &self.sql[..token.range.start];
        let gap = &before[before.trim_end().len()..];
        gap.matches('\n').count()
    }

    /// Starts a line for something at the top level. One empty line stays, and
    /// a comment behind a statement stays there.
    fn new_line(&self, out: &mut String, token: &Token) {
        if out.is_empty() {
            return;
        }
        match self.lines_before(token) {
            0 if token.kind == TokenKind::Comment && !out.ends_with('\n') => out.push(' '),
            0 if out.ends_with("*/") => out.push(' '),
            0 | 1 => {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            _ => {
                let end = out.trim_end_matches('\n').len();
                out.truncate(end);
                out.push_str("\n\n");
            }
        }
    }

    fn statement(&self, tokens: &[Token], options: &FormatOptions) -> String {
        let atoms = self.atoms(tokens, options.keywords);
        let mut words = atoms
            .iter()
            .filter(|atom| atom.kind != Kind::Comment)
            .map(|atom| atom.lower.as_str());
        let layout = match words.next() {
            Some(
                "select" | "with" | "insert" | "replace" | "update" | "delete" | "merge" | "values"
                | "(" | "explain",
            ) => Layout::Query,
            Some("create") => {
                let mut words = words.skip_while(|word| {
                    matches!(
                        *word,
                        "or" | "replace"
                            | "temp"
                            | "temporary"
                            | "unlogged"
                            | "materialized"
                            | "recursive"
                    )
                });
                match words.next() {
                    Some("table") => Layout::Table,
                    Some("view") => Layout::Query,
                    _ => Layout::Keep,
                }
            }
            _ => Layout::Keep,
        };
        let nodes = match layout {
            Layout::Keep => None,
            _ => nest(&atoms),
        };
        match nodes {
            None => self.keep(&atoms),
            Some(nodes) => {
                let mut printer = Printer {
                    atoms: &atoms,
                    options,
                    out: String::new(),
                    line_start: 0,
                    pending: None,
                    last: None,
                };
                match layout {
                    Layout::Table => printer.table(&nodes),
                    _ => printer.query(&nodes, 0),
                }
                printer.out
            }
        }
    }

    /// The atoms with the white space that was between them.
    fn keep(&self, atoms: &[Atom]) -> String {
        let mut out = String::new();
        for (ix, atom) in atoms.iter().enumerate() {
            if let Some(before) = ix.checked_sub(1).map(|ix| &atoms[ix]) {
                out.push_str(&self.sql[before.range.end..atom.range.start]);
            }
            out.push_str(&atom.text);
        }
        out
    }

    /// Joins what must stay together: operators, casts, and placeholders.
    fn atoms(&self, tokens: &[Token], case: KeywordCase) -> Vec<Atom> {
        let mut atoms: Vec<Atom> = Vec::with_capacity(tokens.len());
        let mut ix = 0;
        while let Some(token) = tokens.get(ix) {
            let text = self.text(token);
            // How many of the next tokens follow without a gap.
            let glued = |count: usize| {
                tokens.get(ix + count).is_some()
                    && (0..count).all(|step| {
                        tokens[ix + step].range.end == tokens[ix + step + 1].range.start
                    })
            };
            let next = |ahead: usize| tokens.get(ix + ahead).map(|token| self.text(token));
            let is_word = |ahead: usize| {
                tokens
                    .get(ix + ahead)
                    .is_some_and(|t| t.kind == TokenKind::Word)
            };
            let (kind, count) = match (token.kind, text) {
                (TokenKind::Comment, _) => (Kind::Comment, 1),
                (TokenKind::Word, _) => (Kind::Word, 1),
                (TokenKind::Semicolon, _) => (Kind::Semicolon, 1),
                (TokenKind::Symbol, "(") => (Kind::Open, 1),
                (TokenKind::Symbol, ")") => (Kind::Close, 1),
                (TokenKind::Symbol, "[") => (Kind::OpenBracket, 1),
                (TokenKind::Symbol, "]") => (Kind::CloseBracket, 1),
                (TokenKind::Symbol, ",") => (Kind::Comma, 1),
                (TokenKind::Symbol, ".") => (Kind::Dot, 1),
                (TokenKind::Symbol, ":") if glued(1) && next(1) == Some(":") => (Kind::Cast, 2),
                (TokenKind::Symbol, ":") if glued(1) && next(1) == Some("=") => (Kind::Operator, 2),
                (TokenKind::Symbol, ":") if glued(1) && is_word(1) => {
                    let after_value = ix > 0
                        && tokens[ix - 1].range.end == token.range.start
                        && !is_operator(self.text(&tokens[ix - 1]))
                        && !matches!(self.text(&tokens[ix - 1]), "(" | ",");
                    match after_value {
                        true => (Kind::Colon, 1),
                        false => (Kind::Value, 2),
                    }
                }
                (TokenKind::Symbol, ":") => (Kind::Colon, 1),
                (TokenKind::Symbol, "$")
                    if glued(3) && next(1) == Some("{") && next(3) == Some("}") =>
                {
                    (Kind::Value, 4)
                }
                // `@name` and `@@name`
                (TokenKind::Symbol, "@") if self.dialect.lex_rules().mysql => {
                    let signs = 1 + usize::from(glued(1) && next(1) == Some("@"));
                    match glued(signs) {
                        true => (Kind::Value, signs + 1),
                        false => (Kind::Other, 1),
                    }
                }
                (TokenKind::Symbol, _) if is_operator(text) => {
                    let mut count = 1;
                    while glued(count) && next(count).is_some_and(is_operator) {
                        count += 1;
                    }
                    let run = token.range.start..tokens[ix + count - 1].range.end;
                    (
                        Kind::Operator,
                        operator_length(&self.sql[run], self.dialect.lex_rules()),
                    )
                }
                (TokenKind::Symbol, _) => (Kind::Other, 1),
                _ => (Kind::Value, 1),
            };
            let range = token.range.start..tokens[ix + count - 1].range.end;
            let text = &self.sql[range.clone()];
            let before = &self.sql[..range.start];
            let gap = &before[before.trim_end().len()..];
            let lower = match kind {
                Kind::Word => text.to_ascii_lowercase(),
                Kind::Value | Kind::Comment => String::new(),
                _ => text.to_owned(),
            };
            atoms.push(Atom {
                kind,
                text: text.to_owned(),
                lower,
                range,
                glued: gap.is_empty(),
                own_line: gap.contains('\n'),
                keyword: false,
                spaced: false,
                string: token.kind == TokenKind::String,
            });
            ix += count;
        }
        self.mark_keywords(&mut atoms, case);
        atoms
    }

    /// Whether a reserved word is a function or type of MySQL.
    fn names_function(&self, word: &str) -> bool {
        self.dialect.lex_rules().mysql
            && (matches!(
                word,
                "if" | "char" | "convert" | "database" | "insert" | "mod" | "repeat" | "schema"
            ) || self.dialect.type_category(word) != TypeCategory::Other)
    }

    fn mark_keywords(&self, atoms: &mut [Atom], case: KeywordCase) {
        let words: Vec<usize> = (0..atoms.len())
            .filter(|ix| atoms[*ix].kind != Kind::Comment)
            .collect();
        for (at, ix) in words.iter().copied().enumerate() {
            if atoms[ix].kind != Kind::Word {
                continue;
            }
            let text = |at: Option<usize>| {
                let ix = at.and_then(|at| words.get(at));
                ix.map_or("", |ix| atoms[*ix].lower.as_str())
            };
            let near = Near {
                before: text(at.checked_sub(1)),
                before_that: text(at.checked_sub(2)),
                after: text(Some(at + 1)),
            };
            let word = atoms[ix].lower.clone();
            let reserved = self.dialect.keyword(&word).is_some_and(|k| k.reserved);
            if near.is_keyword(&word, reserved) {
                // `a = values(b)`
                let is_function =
                    self.names_function(&word) || (word == "values" && is_operator(near.before));
                atoms[ix].keyword = true;
                atoms[ix].spaced = takes_space(&word) && !is_function;
                match case {
                    KeywordCase::Keep => {}
                    KeywordCase::Upper => atoms[ix].text = word.to_ascii_uppercase(),
                    KeywordCase::Lower => atoms[ix].text = word,
                }
            }
        }
    }
}

enum Layout {
    Query,
    Table,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Word,
    /// A name in quotes, a string, a number, or a placeholder.
    Value,
    Comment,
    Open,
    Close,
    OpenBracket,
    CloseBracket,
    Comma,
    Dot,
    Cast,
    Colon,
    Semicolon,
    Operator,
    Other,
}

/// One or more tokens that are never pulled apart.
struct Atom {
    kind: Kind,
    /// As it will be written.
    text: String,
    /// Lower case for words and as it is for symbols. Empty for the rest.
    lower: String,
    range: Range<usize>,
    /// Nothing was between it and what came before.
    glued: bool,
    /// A line break was before it.
    own_line: bool,
    /// Not just by name, but also by where it stands.
    keyword: bool,
    /// A keyword with a space between it and a parenthesis.
    spaced: bool,
    string: bool,
}

/// The words around a word.
struct Near<'a> {
    before_that: &'a str,
    before: &'a str,
    after: &'a str,
}

impl Near<'_> {
    /// Most keywords can also be names. Those count only where they can't be.
    fn is_keyword(&self, word: &str, reserved: bool) -> bool {
        if self.before == "." || (self.after == "." && word != "values") {
            return false;
        }
        match word {
            _ if reserved => {
                // Reserved words are fine as a label or a function.
                !(self.before == "as"
                    && !matches!(word, "select" | "with" | "not" | "table" | "on"))
            }
            "insert" => self.after == "into",
            "delete" => matches!(
                self.after,
                "from" | "cascade" | "set" | "restrict" | "no" | ";" | "" | "or" | "on" | "and"
            ),
            "update" => {
                matches!(
                    self.before,
                    "" | ";"
                        | "("
                        | "for"
                        | "do"
                        | "on"
                        | "key"
                        | "or"
                        | "analyze"
                        | ")"
                        | "explain"
                        | "then"
                )
            }
            "set" => !matches!(self.before, "," | "select" | "("),
            "by" => matches!(self.before, "order" | "group" | "partition" | "owned"),
            "values" => !matches!(self.before, "," | "select" | "=") && self.after == "(",
            "over" | "filter" => self.before == ")",
            "partition" => self.after == "by" || self.after == "of",
            "rows" | "range" | "groups" => {
                matches!(self.after, "between" | "unbounded" | "current")
                    || self.before == "next"
                    || self.before == "first"
            }
            "unbounded" => matches!(self.after, "preceding" | "following"),
            "preceding" | "following" => !matches!(self.before, "," | "select"),
            "current" => self.after == "row",
            "row" => matches!(self.before, "current" | "each" | "next" | "first"),
            "between" => !matches!(self.before, "," | "select" | "("),
            "recursive" => matches!(self.before, "with" | "or" | "replace" | "create"),
            "exists" => self.after == "(" || self.before == "if" || self.before == "not",
            "if" => self.after == "exists" || self.after == "not",
            "materialized" => matches!(self.before, "as" | "not" | "create" | "refresh" | "drop"),
            "view" | "index" | "function" | "procedure" | "trigger" | "sequence" | "schema"
            | "type" | "extension" | "policy" | "domain" | "database" | "role" => {
                matches!(
                    self.before,
                    "create"
                        | "replace"
                        | "drop"
                        | "alter"
                        | "unique"
                        | "materialized"
                        | "temp"
                        | "temporary"
                        | "recursive"
                        | "on"
                        | "foreign"
                        | "comment"
                ) && !matches!(self.after, "," | ")" | "=")
            }
            "replace" => self.before == "or",
            "alter" | "drop" | "truncate" | "comment" | "begin" | "commit" | "rollback"
            | "explain" | "merge" | "declare" | "refresh" | "revoke" => {
                matches!(self.before, "" | ";")
                    || (matches!(word, "alter" | "drop")
                        && matches!(self.after, "column" | "constraint" | "not" | "default"))
            }
            "add" | "rename" => matches!(
                self.after,
                "column" | "constraint" | "to" | "primary" | "foreign" | "unique" | "check"
            ),
            "key" => matches!(self.before, "primary" | "foreign" | "no" | "conflict"),
            "cascade" | "restrict" => !matches!(self.before, "," | "select" | "("),
            "nothing" => self.before == "do",
            "conflict" | "duplicate" => self.before == "on",
            "matched" => matches!(self.before, "when" | "not"),
            "nulls" => matches!(self.after, "first" | "last" | "not" | "distinct"),
            "first" | "last" => matches!(self.before, "nulls" | "fetch"),
            "next" => self.before == "fetch",
            "share" | "locked" | "nowait" => {
                matches!(self.before, "for" | "skip" | "share" | "key" | "update")
            }
            "skip" => self.after == "locked",
            "lateral" | "ordinality" => {
                self.before == "with" || self.before == "join" || self.before == ","
            }
            "within" => self.after == "group",
            "escape" => !matches!(self.before, "," | "select" | "("),
            "no" => matches!(self.after, "action" | "key"),
            "action" => self.before == "no",
            "temp" | "temporary" | "unlogged" => self.before == "create",
            "returns" | "language" => {
                self.before != "," && self.before != "select" && self.before != "("
            }
            "generated" => matches!(self.after, "always" | "by"),
            "always" => self.before == "generated",
            "identity" => self.before == "as",
            "stored" => self.before == ")",
            "sets" | "cube" | "rollup" => {
                self.after == "(" && matches!(self.before, "by" | "," | "grouping")
            }
            "grouping" => self.after == "sets",
            "to" => !self.before_that.is_empty(),
            _ => false,
        }
    }
}

/// The tree behind the parentheses.
enum Node {
    Atom(usize),
    /// Without its closing parenthesis if the text has none.
    Group {
        open: usize,
        inside: Vec<Node>,
        close: Option<usize>,
    },
    /// From `case` to `end`.
    Case(Vec<Node>),
}

/// Parentheses inside of each other, more than anybody types. Laying them out
/// takes a piece of the stack for each, which has an end.
const MAX_DEPTH: usize = 100;

/// `None` for what is nested too deeply to lay out.
fn nest(atoms: &[Atom]) -> Option<Vec<Node>> {
    enum Open {
        Group(usize, Kind),
        Case,
    }
    let mut stack: Vec<(Open, Vec<Node>)> = Vec::new();
    let mut nodes = Vec::new();
    for (ix, atom) in atoms.iter().enumerate() {
        if stack.len() > MAX_DEPTH {
            return None;
        }
        let closes = match atom.kind {
            Kind::Close => Some(Kind::Open),
            Kind::CloseBracket => Some(Kind::OpenBracket),
            _ => None,
        };
        match atom.kind {
            Kind::Open | Kind::OpenBracket => {
                let outer = std::mem::take(&mut nodes);
                stack.push((Open::Group(ix, atom.kind), outer));
                continue;
            }
            Kind::Word if atom.keyword && atom.lower == "case" => {
                let outer = std::mem::replace(&mut nodes, vec![Node::Atom(ix)]);
                stack.push((Open::Case, outer));
                continue;
            }
            Kind::Word if atom.lower == "end" && matches!(stack.last(), Some((Open::Case, _))) => {
                nodes.push(Node::Atom(ix));
                if let Some((_, outer)) = stack.pop() {
                    let inside = std::mem::replace(&mut nodes, outer);
                    nodes.push(Node::Case(inside));
                }
                continue;
            }
            _ => {}
        }
        // A `case` without an end stops at the parenthesis around it.
        let open = closes.and_then(|kind| {
            stack
                .iter()
                .rposition(|(open, _)| matches!(open, Open::Group(_, other) if *other == kind))
        });
        let Some(open) = open else {
            nodes.push(Node::Atom(ix));
            continue;
        };
        while stack.len() > open
            && let Some((what, outer)) = stack.pop()
        {
            let close = (stack.len() == open).then_some(ix);
            let inside = std::mem::replace(&mut nodes, outer);
            nodes.push(match what {
                Open::Group(open, _) => Node::Group {
                    open,
                    inside,
                    close,
                },
                Open::Case => Node::Case(inside),
            });
        }
    }
    while let Some((what, outer)) = stack.pop() {
        let inside = std::mem::replace(&mut nodes, outer);
        nodes.push(match what {
            Open::Group(open, _) => Node::Group {
                open,
                inside,
                close: None,
            },
            Open::Case => Node::Case(inside),
        });
    }
    Some(nodes)
}

/// What a line break in front of a part of a query is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clause {
    /// Followed by a list with commas.
    List,
    /// Followed by a condition.
    Condition,
    Join,
    With,
    /// Stands on a line of its own, such as `union`.
    Between,
    Other,
}

struct Printer<'a> {
    atoms: &'a [Atom],
    options: &'a FormatOptions,
    out: String,
    /// Where the current line starts in `out`.
    line_start: usize,
    /// The level of the line that starts before the next atom.
    pending: Option<usize>,
    last: Option<usize>,
}

impl Printer<'_> {
    fn column(&self) -> usize {
        self.out[self.line_start..].chars().count()
    }

    fn break_line(&mut self, level: usize) {
        if self.last.is_some() {
            self.pending = Some(level);
        }
    }

    fn write(&mut self, ix: usize) {
        let atom = &self.atoms[ix];
        let trails = atom.kind == Kind::Comment && !atom.own_line && self.last.is_some();
        if let (Some(level), false) = (self.pending, trails) {
            self.pending = None;
            self.out.push('\n');
            self.line_start = self.out.len();
            self.out.push_str(&" ".repeat(level * self.options.indent));
        } else if let Some(last) = self.last {
            let joined = self.atoms[last].string && atom.string;
            if joined && atom.own_line {
                // The line break is what makes two strings one.
                let column = self.column() - self.atoms[last].text.chars().count();
                self.out.push('\n');
                self.line_start = self.out.len();
                self.out.push_str(&" ".repeat(column));
            } else if self.space(last, ix) {
                self.out.push(' ');
            }
        }
        self.out.push_str(&self.atoms[ix].text);
        if let Some(line) = self.atoms[ix].text.rfind('\n') {
            self.line_start = self.out.len() - (self.atoms[ix].text.len() - line - 1);
        }
        self.last = Some(ix);
    }

    /// Writes a comment that ends its line, or stands on its own. Whatever
    /// follows goes to a new line of this level.
    fn comment(&mut self, ix: usize, level: usize) {
        let atom = &self.atoms[ix];
        if atom.own_line && self.pending.is_none() {
            self.break_line(level);
        }
        let own_line = atom.own_line;
        let ends_line = !atom.text.starts_with("/*");
        let next_line = self.atoms.get(ix + 1).is_some_and(|next| next.own_line);
        self.write(ix);
        if (ends_line || (own_line && next_line)) && self.pending.is_none() {
            self.break_line(level);
        }
    }

    fn space(&self, left: usize, right: usize) -> bool {
        let (a, b) = (&self.atoms[left], &self.atoms[right]);
        match (a.kind, b.kind) {
            (Kind::Comment, _) | (_, Kind::Comment) => true,
            (_, Kind::Comma | Kind::Semicolon | Kind::Close | Kind::CloseBracket) => false,
            (Kind::Open | Kind::OpenBracket, _) => false,
            (Kind::Comma, _) => true,
            (Kind::Dot | Kind::Colon | Kind::Other, _)
            | (_, Kind::Dot | Kind::Colon | Kind::Other) => !b.glued,
            (Kind::Cast, _) | (_, Kind::Cast) => false,
            (_, Kind::OpenBracket) => !b.glued,
            (Kind::Word, Kind::Open) => match a.spaced {
                true => true,
                false => !b.glued,
            },
            (Kind::Value, Kind::Open) => !b.glued,
            (Kind::Operator, _) if self.is_sign(left) => !b.glued,
            // `count(*)` and `t.*` are covered above.
            _ => true,
        }
    }

    /// Whether an operator stands in front of its only operand, as in `-1`.
    fn is_sign(&self, ix: usize) -> bool {
        if self.atoms[ix].text == "*" {
            return false;
        }
        let before = self.atoms[..ix]
            .iter()
            .rev()
            .find(|a| a.kind != Kind::Comment);
        before.is_none_or(|before| match before.kind {
            Kind::Word => {
                before.keyword
                    && !matches!(before.lower.as_str(), "end" | "null" | "true" | "false")
            }
            Kind::Value | Kind::Close | Kind::CloseBracket => false,
            _ => true,
        })
    }

    /// The width on one line, or `None` if a line has to end inside.
    fn width(&self, nodes: &[Node]) -> Option<usize> {
        let mut measure = Measure::default();
        self.measure(nodes, &mut measure)?;
        Some(measure.width)
    }

    fn measure(&self, nodes: &[Node], measure: &mut Measure) -> Option<()> {
        for node in nodes {
            match node {
                Node::Atom(ix) => self.measure_atom(*ix, measure)?,
                Node::Group {
                    open,
                    inside,
                    close,
                } => {
                    self.measure_atom(*open, measure)?;
                    self.measure(inside, measure)?;
                    if let Some(close) = close {
                        self.measure_atom(*close, measure)?;
                    }
                }
                Node::Case(inside) => self.measure(inside, measure)?,
            }
        }
        Some(())
    }

    fn measure_atom(&self, ix: usize, measure: &mut Measure) -> Option<()> {
        let atom = &self.atoms[ix];
        let joined = measure.last.is_some_and(|last| self.atoms[last].string) && atom.string;
        let ends_line =
            atom.kind == Kind::Comment && (!atom.text.starts_with("/*") || atom.own_line);
        if atom.text.contains('\n') || ends_line || joined {
            return None;
        }
        measure.width += atom.text.chars().count();
        measure.width += usize::from(measure.last.is_some_and(|last| self.space(last, ix)));
        measure.last = Some(ix);
        Some(())
    }

    /// Whether this can follow on the current line.
    fn fits(&self, nodes: &[Node]) -> bool {
        let column = match self.pending {
            Some(level) => level * self.options.indent,
            None => self.column() + 1,
        };
        self.width(nodes)
            .is_some_and(|width| column + width <= self.options.width)
    }

    fn is_comment(&self, node: &Node) -> bool {
        matches!(node, Node::Atom(ix) if self.atoms[*ix].kind == Kind::Comment)
    }

    /// The keyword at this place, or an empty text.
    fn word(&self, nodes: &[Node], at: usize) -> &str {
        match nodes.get(at) {
            Some(Node::Atom(ix)) if self.atoms[*ix].keyword => &self.atoms[*ix].lower,
            _ => "",
        }
    }

    fn is_comma(&self, node: &Node) -> bool {
        is_comma(self.atoms, node)
    }

    fn is_query(&self, nodes: &[Node]) -> bool {
        let mut nodes = nodes.iter().skip_while(|node| self.is_comment(node));
        match nodes.next() {
            Some(Node::Atom(ix)) => {
                let atom = &self.atoms[*ix];
                atom.keyword
                    && matches!(
                        atom.lower.as_str(),
                        "select" | "with" | "values" | "insert" | "update" | "delete"
                    )
            }
            // `(select 1) union (select 2)`
            Some(Node::Group { inside, .. }) => self.is_query(inside) && nodes.next().is_some(),
            _ => false,
        }
    }

    /// Writes nodes one after another. Lines that have to break go on one
    /// level deeper than `level`, which is that of the current line.
    fn inline(&mut self, nodes: &[Node], level: usize) {
        for node in nodes {
            match node {
                Node::Atom(ix) if self.atoms[*ix].kind == Kind::Comment => {
                    self.comment(*ix, level + 1);
                }
                Node::Atom(ix) => self.write(*ix),
                Node::Group {
                    open,
                    inside,
                    close,
                } => self.group(*open, inside, *close, level, false),
                Node::Case(inside) => self.case(inside, level),
            }
        }
    }

    fn group(
        &mut self,
        open: usize,
        inside: &[Node],
        close: Option<usize>,
        level: usize,
        block: bool,
    ) {
        self.write(open);
        let flat = self.atoms[open].kind == Kind::OpenBracket || (self.fits(inside) && !block);
        if flat || inside.is_empty() {
            self.inline(inside, level);
        } else {
            self.break_line(level + 1);
            if self.is_query(inside) {
                self.query(inside, level + 1);
            } else if inside.iter().any(|node| self.is_comma(node)) {
                self.list(inside, level + 1);
            } else {
                self.condition(inside, level + 1, level + 1);
            }
            self.break_line(level);
        }
        if let Some(close) = close {
            self.write(close);
        }
    }

    fn case(&mut self, nodes: &[Node], level: usize) {
        if self.fits(nodes) {
            return self.inline(nodes, level);
        }
        let mut from = 0;
        for at in 0..nodes.len() {
            let to_level = match self.word(nodes, at) {
                "when" | "else" => level + 1,
                "end" if at + 1 == nodes.len() => level,
                _ => continue,
            };
            self.inline(&nodes[from..at], level + 1);
            self.break_line(to_level);
            from = at;
        }
        self.inline(&nodes[from..], level + 1);
    }

    /// One item per line, each at `level`.
    fn list(&mut self, nodes: &[Node], level: usize) {
        let atoms = self.atoms;
        for item in nodes.split_inclusive(|node| is_comma(atoms, node)) {
            let comments = item.iter().take_while(|node| self.is_comment(node)).count();
            for node in &item[..comments] {
                if let Node::Atom(ix) = node {
                    self.comment(*ix, level);
                }
            }
            self.inline(&item[comments..], level);
            if item.last().is_some_and(|node| self.is_comma(node)) {
                self.break_line(level);
            }
        }
    }

    /// Breaks before each `and` and `or`.
    fn condition(&mut self, nodes: &[Node], level: usize, deeper: usize) {
        if self.fits(nodes) {
            return self.inline(nodes, level);
        }
        let mut from = 0;
        let mut between = false;
        for at in 0..nodes.len() {
            match self.word(nodes, at) {
                "between" => between = true,
                "and" if between => between = false,
                "and" | "or" => {
                    self.inline(&nodes[from..at], deeper);
                    self.break_line(deeper);
                    from = at;
                }
                _ => {}
            }
        }
        self.inline(&nodes[from..], deeper);
    }

    fn query(&mut self, nodes: &[Node], level: usize) {
        // Where each clause starts, including comments on their own lines
        // before it.
        let mut starts: Vec<(usize, usize, Clause, usize)> = Vec::new();
        let mut before = "";
        let mut at = 0;
        while at < nodes.len() {
            if self.is_comment(&nodes[at]) {
                at += 1;
                continue;
            }
            let first = starts.is_empty();
            let found = self.clause(nodes, at, before, first);
            if found.is_some() || first {
                let (clause, words) = found.unwrap_or((Clause::Other, 0));
                let mut from = at;
                while from > 0
                    && let Node::Atom(ix) = &nodes[from - 1]
                    && self.atoms[*ix].kind == Kind::Comment
                    && (self.atoms[*ix].own_line || first)
                {
                    from -= 1;
                }
                starts.push((from, at, clause, words));
                at += words.max(1);
            } else {
                at += 1;
            }
            before = self.word(nodes, at - 1);
        }
        if starts.is_empty() {
            return self.inline(nodes, level);
        }
        for (ix, (from, at, clause, words)) in starts.iter().copied().enumerate() {
            let end = starts.get(ix + 1).map_or(nodes.len(), |next| next.0);
            if ix > 0 {
                self.break_line(level);
            }
            for node in &nodes[from..at] {
                if let Node::Atom(comment) = node {
                    self.comment(*comment, level);
                }
            }
            self.inline(&nodes[at..at + words], level);
            self.clause_body(&nodes[at + words..end], clause, level);
        }
    }

    fn clause_body(&mut self, body: &[Node], clause: Clause, level: usize) {
        match clause {
            Clause::List => {
                let several = body.iter().any(|node| self.is_comma(node));
                if several && !self.fits(body) {
                    self.break_line(level + 1);
                    self.list(body, level + 1);
                } else {
                    self.inline(body, level);
                }
            }
            Clause::Condition | Clause::Join => self.condition(body, level, level + 1),
            Clause::With => {
                for node in body {
                    match node {
                        Node::Group {
                            open,
                            inside,
                            close,
                        } => {
                            let block = self.is_query(inside);
                            self.group(*open, inside, *close, level, block);
                        }
                        _ => self.inline(std::slice::from_ref(node), level),
                    }
                    if self.is_comma(node) {
                        self.break_line(level);
                    }
                }
            }
            Clause::Between => {
                self.break_line(level);
                self.inline(body, level);
            }
            Clause::Other => self.inline(body, level),
        }
    }

    /// The clause that starts at a node, and how many words name it.
    fn clause(
        &self,
        nodes: &[Node],
        at: usize,
        before: &str,
        first: bool,
    ) -> Option<(Clause, usize)> {
        let word = |ahead: usize| self.word(nodes, at + ahead);
        let after_operator = at.checked_sub(1).is_some_and(
            |at| matches!(&nodes[at], Node::Atom(ix) if self.atoms[*ix].kind == Kind::Operator),
        );
        let found = match word(0) {
            "select" => (
                Clause::List,
                1 + usize::from(matches!(word(1), "distinct" | "all")),
            ),
            "from" if !matches!(before, "delete" | "distinct") => (Clause::List, 1),
            "where" | "having" => (Clause::Condition, 1),
            "group" | "order" if word(1) == "by" => (Clause::List, 2),
            "limit" | "offset" | "fetch" | "window" => (Clause::Other, 1),
            "returning" => (Clause::List, 1),
            "for" if matches!(word(1), "update" | "share" | "no" | "key") => (Clause::Other, 1),
            "union" | "intersect" | "except" => (
                Clause::Between,
                1 + usize::from(matches!(word(1), "all" | "distinct")),
            ),
            // `a = values(b)`
            "values" if !after_operator => (Clause::List, 1),
            "set" if !matches!(before, "update" | "delete" | "then") => (Clause::List, 1),
            "insert" | "update" | "delete" | "merge"
                if !matches!(before, "for" | "do" | "then" | "key") =>
            {
                (Clause::Other, 1)
            }
            "with" if first || matches!(before, "as" | "explain" | "analyze" | "verbose") => {
                (Clause::With, 1 + usize::from(word(1) == "recursive"))
            }
            "on" if word(1) == "conflict" => (Clause::Other, 2),
            "on" if word(1) == "duplicate" && word(3) == "update" => (Clause::List, 4),
            "lock" if word(1) == "in" => (Clause::Other, 2),
            "using" => (Clause::Join, 1),
            "when" => (Clause::Other, 1),
            "join" => (Clause::Join, 1),
            "straight_join" if before != "select" => (Clause::Join, 1),
            "left" | "right" | "full" | "inner" | "cross" | "natural" => {
                let words = (1..4).find(|ahead| word(*ahead) == "join")?;
                (Clause::Join, words + 1)
            }
            _ => return None,
        };
        // `join a using (b)` belongs together.
        if word(0) == "using"
            && matches!(nodes.get(at + 1), Some(Node::Group { inside, .. }) if !self.is_query(inside))
        {
            return None;
        }
        Some(found)
    }

    fn table(&mut self, nodes: &[Node]) {
        let is_select = (0..nodes.len()).any(|at| {
            matches!(self.word(nodes, at), "select" | "with")
                && at
                    .checked_sub(1)
                    .is_some_and(|at| self.word(nodes, at) == "as")
        });
        if is_select {
            return self.query(nodes, 0);
        }
        let mut done = false;
        for node in nodes {
            match node {
                Node::Group {
                    open,
                    inside,
                    close,
                } if !done => {
                    done = true;
                    let block = inside.iter().any(|node| self.is_comma(node));
                    self.group(*open, inside, *close, 0, block);
                }
                _ => self.inline(std::slice::from_ref(node), 0),
            }
        }
    }
}

fn is_comma(atoms: &[Atom], node: &Node) -> bool {
    matches!(node, Node::Atom(ix) if atoms[*ix].kind == Kind::Comma)
}

#[derive(Default)]
struct Measure {
    width: usize,
    last: Option<usize>,
}

/// Keywords that aren't functions, so a parenthesis stands apart from them.
fn takes_space(keyword: &str) -> bool {
    !matches!(
        keyword,
        "left"
            | "right"
            | "any"
            | "all"
            | "some"
            | "array"
            | "row"
            | "replace"
            | "truncate"
            | "range"
            | "cast"
            | "collation"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::PostgresDialect;

    fn pretty(sql: &str) -> String {
        let options = FormatOptions::default();
        format(sql, &PostgresDialect, &options).unwrap_or_else(|| panic!("refused: {sql}"))
    }

    #[track_caller]
    fn check(sql: &str, expected: &str) {
        let out = pretty(sql);
        assert_eq!(out, expected, "\n{out}\n");
        assert_eq!(pretty(&out), out, "formatting twice changes it again");
    }

    #[test]
    fn queries() {
        check("select   1", "select 1");
        check(
            "select a,b , count( * ) from t as x where a=1 and b<>'x' group by a,b order by 1 desc limit 10",
            "select a, b, count(*)\nfrom t as x\nwhere a = 1 and b <> 'x'\ngroup by a, b\norder by 1 desc\nlimit 10",
        );
        check(
            "select o.id, o.total::numeric(10,2) from orders o left outer join customers c on c.id=o.customer_id join x using (id)",
            "select o.id, o.total::numeric(10, 2)\nfrom orders o\nleft outer join customers c on c.id = o.customer_id\njoin x using (id)",
        );
        check(
            "select first_column_name, second_column_name, third_column_name, fourth_column_name from t",
            "select\n    first_column_name,\n    second_column_name,\n    third_column_name,\n    fourth_column_name\nfrom t",
        );
        check(
            "with a as (select 1), b as (select 2) select * from a union all select * from b",
            "with a as (\n    select 1\n),\nb as (\n    select 2\n)\nselect *\nfrom a\nunion all\nselect *\nfrom b",
        );
    }

    #[test]
    fn long_conditions_break_at_and() {
        check(
            "select 1 from t where first_column between 1 and 2 and second_column = 'some text' or third_column is not null",
            "select 1\nfrom t\nwhere first_column between 1 and 2\n    and second_column = 'some text'\n    or third_column is not null",
        );
    }

    #[test]
    fn nested_queries_and_cases() {
        check(
            "select * from (select id, name, created_at, updated_at from customers where active and deleted_at is null) c",
            "select *\nfrom (\n    select id, name, created_at, updated_at\n    from customers\n    where active and deleted_at is null\n) c",
        );
        check(
            "select case when status = 'paid' then 'The money arrived' when status = 'open' then 'Still waiting' else 'Unknown' end from t",
            "select case\n    when status = 'paid' then 'The money arrived'\n    when status = 'open' then 'Still waiting'\n    else 'Unknown'\nend\nfrom t",
        );
        check(
            "select a in(1,2) from t where exists(select 1)",
            "select a in (1, 2)\nfrom t\nwhere exists (select 1)",
        );
    }

    #[test]
    fn changes_of_rows() {
        check(
            "insert into t(a,b) values(1,2),(3,4) on conflict(a) do update set b=excluded.b returning *",
            "insert into t(a, b)\nvalues (1, 2), (3, 4)\non conflict (a) do update set b = excluded.b\nreturning *",
        );
        check(
            "update t set a=1,b=-2 where id=3",
            "update t\nset a = 1, b = -2\nwhere id = 3",
        );
        check(
            "delete from t using u where t.id=u.id",
            "delete from t\nusing u\nwhere t.id = u.id",
        );
        check(
            "create table a(id int primary key,b text not null)",
            "create table a(\n    id int primary key,\n    b text not null\n)",
        );
    }

    #[test]
    fn several_statements_keep_their_distance() {
        check(
            "select 1;select 2;\n\n\n\nselect 3;\n",
            "select 1;\nselect 2;\n\nselect 3;\n",
        );
        check(
            "-- a\nselect 1; -- b\n-- c\n\nselect 2",
            "-- a\nselect 1; -- b\n-- c\n\nselect 2",
        );
        // What isn't understood stays as it is.
        check(
            "alter  table t\n  add column a int",
            "alter  table t\n  add column a int",
        );
    }

    #[test]
    fn comments_stay() {
        check(
            "select a, -- first\nb /* second */ from t -- end\nwhere x -- why\n and y",
            "select\n    a, -- first\n    b /* second */\nfrom t -- end\nwhere x -- why\n    and y",
        );
        check(
            "select 1\n-- before from\nfrom t",
            "select 1\n-- before from\nfrom t",
        );
        check("/* hint */ select 1", "/* hint */ select 1");
    }

    #[test]
    fn keyword_case() {
        let upper = FormatOptions {
            keywords: KeywordCase::Upper,
            ..FormatOptions::default()
        };
        let format = |sql| format(sql, &PostgresDialect, &upper).unwrap();
        assert_eq!(
            format(
                "select name, value, t.key as type, count(*) filter(where a) from t order by date nulls last"
            ),
            "SELECT name, value, t.key AS type, count(*) FILTER (WHERE a)\nFROM t\nORDER BY date NULLS LAST"
        );
        assert_eq!(
            format("create table if not exists t (key text primary key)"),
            "CREATE TABLE IF NOT EXISTS t (key text PRIMARY KEY)"
        );
        assert_eq!(
            format("alter table \"select\" add column a int"),
            "ALTER TABLE \"select\" ADD COLUMN a int"
        );
        let lower = FormatOptions {
            keywords: KeywordCase::Lower,
            ..FormatOptions::default()
        };
        assert_eq!(
            super::format("SELECT Name FROM T", &PostgresDialect, &lower).unwrap(),
            "select Name\nfrom T"
        );
    }

    #[test]
    fn placeholders_and_operators_stay_whole() {
        check(
            "select a->>'b',c::int,x[1:n],x[1 : n],$1,:name,${other_name} from t where a=:id and b@>'{}' and c<=-1 and d= - 2",
            "select a ->> 'b', c::int, x[1:n], x[1 : n], $1, :name, ${other_name}\nfrom t\nwhere a = :id and b @> '{}' and c <= -1 and d = - 2",
        );
        check("select 'a'\n'b'", "select 'a'\n       'b'");
        check(
            "select E'\\'' , $x$ a  b $x$",
            "select E'\\'', $x$ a  b $x$",
        );
    }

    #[test]
    fn what_is_nested_too_deeply_keeps_its_layout() {
        // Laid out, this would take more of the stack than there is.
        let sql = format!("select  {}1{}", "(".repeat(100_000), ")".repeat(100_000));
        assert_eq!(pretty(&sql), sql);
        pretty(&"select (".repeat(100_000));
        pretty(&"select case when ".repeat(100_000));
    }

    #[test]
    fn refuses_what_is_unfinished() {
        for sql in ["select 'a", "select /* a", "select $$ a", "select \"a"] {
            assert_eq!(
                format(sql, &PostgresDialect, &FormatOptions::default()),
                None
            );
        }
    }

    #[test]
    fn notices_every_change_of_meaning() {
        let same = |a, b| same_meaning(a, b, &PostgresDialect);
        assert!(same("select  a", "SELECT a"));
        for (a, b) in [
            ("select a", "select A"),
            ("select 'a'", "select 'A'"),
            ("a <= b", "a < = b"),
            ("a::int", "a: :int"),
            ("- - 1", "-- 1"),
            ("- - 1", "- -1 a"),
            ("a - -1", "a --1"),
            ("'a'\n'b'", "'a' 'b'"),
            ("a -- b\nc", "a -- b c"),
            (":name", ": name"),
            ("select \"A\"", "select \"a\""),
        ] {
            assert!(!same(a, b), "{a} / {b}");
        }
    }

    #[test]
    fn keeps_parameters() {
        let sql =
            "select * from t where a=:name and b in (${min},$1) and c::date>:from::date -- :x";
        let out = format(sql, &PostgresDialect, &FormatOptions::default()).unwrap();
        let names = |sql: &str| {
            let found = crate::sql::params::parameters(sql, &PostgresDialect);
            found.into_iter().map(|p| p.name).collect::<Vec<_>>()
        };
        assert_eq!(names(sql).len(), 4);
        assert_eq!(names(sql), names(&out), "{out}");
    }

    /// Whatever the text, the result has the same tokens or there is none.
    #[test]
    fn survives_every_cut_of_a_text() {
        let sql = "with a as (select case when x then 1 else 2 end, 'é🦦' from t) -- c\n insert into b (c) \
                   select /* d */ $1::int[] from a, (values (1), (2)) v where ((x or y) and z) ;; create \
                   table t (a int, b text); update t set a = 1 where b in (1) returning *";
        let options = FormatOptions {
            width: 12,
            ..FormatOptions::default()
        };
        for (start, _) in sql.char_indices() {
            for (len, _) in sql[start..].char_indices() {
                let part = &sql[start..start + len];
                if let Some(out) = format(part, &PostgresDialect, &options) {
                    assert!(same_meaning(part, &out, &PostgresDialect));
                } else {
                    let rules = PostgresDialect.lex_rules();
                    assert!(
                        tokens(part, rules).any(|token| !token.finished),
                        "refused: {part}"
                    );
                }
            }
        }
    }
}
