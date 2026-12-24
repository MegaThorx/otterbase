//! Reads queries and changes of rows, or gives up. Unlike
//! [`analyze`](crate::sql::analysis::analyze), it never guesses: whoever gets a
//! tree can rely on nothing having been left out.

mod mysql;

use std::ops::Range;

use super::{Grammar, tree::*};
use crate::{
    dialect::{Dialect, Token, TokenKind, tokens},
    sql::analysis::{Name, unquote},
};

/// The statement isn't one of those we know, or it has a mistake.
#[derive(Debug)]
pub struct Stop {
    /// Where reading ended, to find gaps in here.
    #[allow(dead_code, reason = "shown when a test fails")]
    pub at: usize,
}

type Parsed<T> = Result<T, Stop>;

/// Deeper nesting than anybody writes, but not than the stack can take.
const MAX_DEPTH: usize = 60;
/// Longer chains of operators would take the stack as well.
const MAX_CHAIN: usize = 500;

/// How strongly an operator binds. Higher is stronger.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Bind {
    Or,
    And,
    Not,
    Is,
    Compare,
    /// `between`, `in`, `like`
    Range,
    Other,
    Sum,
    Product,
    Power,
    /// A sign, and `at time zone`.
    Sign,
}

pub fn parse(sql: &str, dialect: &dyn Dialect, grammar: &Grammar) -> Parsed<Statement> {
    let all = tokens(sql, dialect.lex_rules()).filter(|token| token.kind != TokenKind::Comment);
    let mut parser = Parser {
        sql,
        dialect,
        grammar,
        tokens: all.collect(),
        at: 0,
        depth: 0,
    };
    if parser.tokens.iter().any(|token| !token.finished) {
        return parser.stop();
    }
    let statement = match grammar.mysql {
        Some(_) => parser.my_top()?,
        None => parser.top()?,
    };
    parser.eat_kind(TokenKind::Semicolon);
    match parser.done() {
        true => Ok(statement),
        false => parser.stop(),
    }
}

struct Parser<'a> {
    sql: &'a str,
    dialect: &'a dyn Dialect,
    grammar: &'a Grammar,
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
}

impl Parser<'_> {
    fn stop<T>(&self) -> Parsed<T> {
        Err(Stop { at: self.start() })
    }

    fn done(&self) -> bool {
        self.at >= self.tokens.len()
    }

    fn text(&self, at: usize) -> &str {
        let token = self.tokens.get(at);
        token.map_or("", |token| &self.sql[token.range.clone()])
    }

    fn kind(&self, at: usize) -> Option<TokenKind> {
        self.tokens.get(at).map(|token| token.kind)
    }

    /// Where the next token starts, or the end.
    fn start(&self) -> usize {
        let token = self.tokens.get(self.at);
        token.map_or(self.sql.len(), |token| token.range.start)
    }

    /// Where the last token ended.
    fn end(&self) -> usize {
        let last = self.at.checked_sub(1).and_then(|at| self.tokens.get(at));
        last.map_or(0, |token| token.range.end)
    }

    fn is_at(&self, at: usize, word: &str) -> bool {
        matches!(
            self.kind(at),
            Some(TokenKind::Word | TokenKind::Symbol | TokenKind::Semicolon)
        ) && self.text(at).eq_ignore_ascii_case(word)
    }

    fn is(&self, word: &str) -> bool {
        self.is_at(self.at, word)
    }

    fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }

    /// Whether these words follow each other here.
    fn are(&self, words: &[&str]) -> bool {
        let mut words = words.iter().enumerate();
        words.all(|(ix, word)| self.is_at(self.at + ix, word))
    }

    fn eat(&mut self, word: &str) -> bool {
        let found = self.is(word);
        self.at += usize::from(found);
        found
    }

    fn eat_all(&mut self, words: &[&str]) -> bool {
        let found = self.are(words);
        self.at += if found { words.len() } else { 0 };
        found
    }

    fn eat_any(&mut self, words: &[&str]) -> bool {
        words.iter().any(|word| self.eat(word))
    }

    fn eat_kind(&mut self, kind: TokenKind) -> bool {
        let found = self.kind(self.at) == Some(kind);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, word: &str) -> Parsed<()> {
        match self.eat(word) {
            true => Ok(()),
            false => self.stop(),
        }
    }

    fn expect_all(&mut self, words: &[&str]) -> Parsed<()> {
        words.iter().try_for_each(|word| self.expect(word))
    }

    /// Whether a token and the one before it have nothing between them.
    fn touches(&self, at: usize) -> bool {
        match (at.checked_sub(1), self.tokens.get(at)) {
            (Some(before), Some(token)) => self.tokens[before].range.end == token.range.start,
            _ => false,
        }
    }

    // --- Names ---

    fn is_name(&self, at: usize) -> bool {
        match self.kind(at) {
            Some(TokenKind::QuotedIdentifier) => true,
            Some(TokenKind::Word) => {
                let keyword = self.dialect.keyword(self.text(at));
                !keyword.is_some_and(|keyword| keyword.reserved)
            }
            _ => false,
        }
    }

    /// The next token as a name, whatever word it is.
    fn any_word(&mut self) -> Parsed<Name> {
        let Some(token) = self.tokens.get(self.at) else {
            return self.stop();
        };
        let text = &self.sql[token.range.clone()];
        // `U&"\0061"` would have to be decoded.
        let (text, quoted) = match token.kind {
            TokenKind::QuotedIdentifier if !text.starts_with(['u', 'U']) => (unquote(text), true),
            TokenKind::Word => (self.dialect.fold(text), false),
            _ => return self.stop(),
        };
        let range = token.range.clone();
        self.at += 1;
        Ok(Name {
            text,
            quoted,
            range,
        })
    }

    fn name(&mut self) -> Parsed<Name> {
        match self.is_name(self.at) {
            true => self.any_word(),
            false => self.stop(),
        }
    }

    /// `a.b.c`
    fn path(&mut self) -> Parsed<Vec<Name>> {
        let mut path = vec![self.name()?];
        while self.is(".") && !self.is_at(self.at + 1, "*") {
            self.at += 1;
            path.push(self.any_word()?);
        }
        Ok(path)
    }

    /// `(a, b)`
    fn names(&mut self) -> Parsed<Vec<Name>> {
        self.expect("(")?;
        let names = self.list(Self::name)?;
        self.expect(")")?;
        Ok(names)
    }

    fn list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Parsed<T>) -> Parsed<Vec<T>> {
        let mut items = vec![item(self)?];
        while self.eat(",") {
            items.push(item(self)?);
        }
        Ok(items)
    }

    // --- Statements ---

    fn top(&mut self) -> Parsed<Statement> {
        if self.eat("explain") {
            if self.eat("(") {
                while !self.done() && !self.is(")") {
                    self.at += 1;
                }
                self.expect(")")?;
            }
            while self.eat_any(&["analyze", "analyse", "verbose"]) {}
        }
        if !self.eat("create") {
            return self.statement();
        }
        self.eat_all(&["or", "replace"]);
        self.eat_any(&["temp", "temporary", "unlogged"]);
        let view = self.eat_all(&["materialized", "view"]) || self.eat("view");
        if !view {
            self.expect("table")?;
        }
        self.eat_all(&["if", "not", "exists"]);
        self.path()?;
        if self.is("(") {
            self.names()?;
        }
        if self.eat_all(&["with", "("]) {
            while !self.done() && !self.eat(")") {
                self.at += 1;
            }
        }
        self.expect("as")?;
        let query = self.query()?;
        if self.eat("with") && !self.eat_all(&["no", "data"]) && !self.eat("data") {
            self.eat_any(&["cascaded", "local"]);
            self.expect_all(&["check", "option"])?;
        }
        Ok(Statement::Query(query))
    }

    fn starts_query(&self, mut at: usize) -> bool {
        while self.is_at(at, "(") {
            at += 1;
        }
        ["select", "with", "values", "table"]
            .iter()
            .any(|word| self.is_at(at, word))
    }

    fn statement(&mut self) -> Parsed<Statement> {
        let with = self.with()?;
        if self.is("insert") {
            return Ok(Statement::Insert(Box::new(self.insert(with)?)));
        }
        if self.is("update") {
            return Ok(Statement::Update(Box::new(self.update(with)?)));
        }
        if self.is("delete") {
            return Ok(Statement::Delete(Box::new(self.delete(with)?)));
        }
        Ok(Statement::Query(self.query_after(with)?))
    }

    fn with(&mut self) -> Parsed<With> {
        let mut with = With::default();
        if !self.eat("with") {
            return Ok(with);
        }
        with.recursive = self.eat("recursive");
        with.ctes = self.list(|this| {
            let name = this.name()?;
            let columns = match this.is("(") {
                true => this.names()?,
                false => Vec::new(),
            };
            this.expect("as")?;
            this.eat("not");
            this.eat("materialized");
            this.expect("(")?;
            let body = this.nested(Self::statement)?;
            this.expect(")")?;
            Ok(Cte {
                range: name.range.start..this.end(),
                name,
                columns,
                body,
            })
        })?;
        Ok(with)
    }

    fn nested<T>(&mut self, inner: impl FnOnce(&mut Self) -> Parsed<T>) -> Parsed<T> {
        if self.depth >= MAX_DEPTH {
            return self.stop();
        }
        self.depth += 1;
        let result = inner(self);
        self.depth -= 1;
        result
    }

    fn query(&mut self) -> Parsed<Query> {
        let with = self.with()?;
        self.query_after(with)
    }

    fn query_after(&mut self, with: With) -> Parsed<Query> {
        let start = self.start();
        let mut body = self.term()?;
        let mut parts = 0;
        while self.eat_any(&["union", "intersect", "except"]) {
            if !self.eat("all") {
                self.eat("distinct");
            }
            parts += 1;
            if parts > MAX_CHAIN {
                return self.stop();
            }
            let plain = |body, range| Query {
                with: With::default(),
                body,
                order: Vec::new(),
                limit: Vec::new(),
                one_row: false,
                range,
            };
            let left = plain(body, start..self.end());
            let from = self.start();
            let right = self.term()?;
            let right = plain(right, from..self.end());
            body = Body::Set(Box::new(left), Box::new(right));
        }
        let mut query = Query {
            with,
            body,
            order: Vec::new(),
            limit: Vec::new(),
            one_row: false,
            range: start..start,
        };
        if self.eat_all(&["order", "by"]) {
            query.order = self.order()?;
        }
        loop {
            if self.eat("limit") {
                if !self.eat("all") {
                    let limit = self.expr()?;
                    query.one_row |= matches!(limit.kind, ExprKind::Number(1));
                    query.limit.push(limit);
                }
            } else if self.eat("offset") {
                query.limit.push(self.expr()?);
                self.eat_any(&["row", "rows"]);
            } else if self.eat("fetch") {
                if !self.eat_any(&["first", "next"]) {
                    return self.stop();
                }
                if !self.is_any(&["row", "rows"]) {
                    query.limit.push(self.bound(Bind::Sum)?);
                }
                if !self.eat_any(&["row", "rows"])
                    || !(self.eat("only") || self.eat_all(&["with", "ties"]))
                {
                    return self.stop();
                }
            } else if self.eat("for") {
                let known = self.eat("update")
                    || self.eat_all(&["no", "key", "update"])
                    || self.eat("share")
                    || self.eat_all(&["key", "share"]);
                if !known {
                    return self.stop();
                }
                if self.eat("of") {
                    self.list(Self::path)?;
                }
                if !self.eat("nowait") {
                    self.eat_all(&["skip", "locked"]);
                }
            } else {
                break;
            }
        }
        query.range = start..self.end();
        Ok(query)
    }

    fn term(&mut self) -> Parsed<Body> {
        if self.eat("(") {
            let inner = self.nested(Self::query)?;
            self.expect(")")?;
            return Ok(Body::Nested(Box::new(inner)));
        }
        if self.eat("values") {
            let rows = self.list(|this| {
                this.expect("(")?;
                let row = this.list(Self::value)?;
                this.expect(")")?;
                Ok(row)
            })?;
            return Ok(Body::Values(rows));
        }
        if self.eat("table") {
            self.eat("only");
            return Ok(Body::Table(self.path()?));
        }
        self.expect("select")?;
        Ok(Body::Select(Box::new(self.select()?)))
    }

    /// An expression, or `default`.
    fn value(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.is("default") {
            self.at += 1;
            return Ok(self.made(start, ExprKind::Constant));
        }
        self.expr()
    }

    fn select(&mut self) -> Parsed<Select> {
        let mut select = Select::default();
        if self.eat("distinct") {
            if self.eat("on") {
                self.expect("(")?;
                select.distinct_on = self.list(Self::expr)?;
                self.expect(")")?;
            }
        } else {
            self.eat("all");
        }
        let empty = self.done()
            || self.is_any(&[
                "from",
                "where",
                "group",
                "having",
                "window",
                "union",
                "intersect",
                "except",
                "order",
                "limit",
                "offset",
                "fetch",
                "for",
                "into",
                ")",
                ";",
            ]);
        if !empty {
            select.output = self.outputs()?;
        }
        if self.eat("into") {
            self.eat_any(&["temp", "temporary", "unlogged"]);
            self.eat("table");
            self.path()?;
        }
        if self.eat("from") {
            select.from = self.list(Self::from)?;
        }
        if self.eat("where") {
            select.condition = Some(self.expr()?);
        }
        select.condition_end = self.end();
        if self.eat_all(&["group", "by"]) {
            if !self.eat("all") {
                self.eat("distinct");
            }
            loop {
                self.grouping(&mut select)?;
                if !self.eat(",") {
                    break;
                }
            }
            select.group_end = Some(self.end());
        }
        if self.eat("having") {
            select.having = Some(self.expr()?);
        }
        if self.eat("window") {
            let windows = self.list(|this| {
                this.name()?;
                this.expect("as")?;
                this.window()
            })?;
            select.windows = windows.into_iter().flatten().collect();
        }
        Ok(select)
    }

    fn grouping(&mut self, select: &mut Select) -> Parsed<()> {
        if self.eat_all(&["(", ")"]) {
            select.grouping_sets = true;
            return Ok(());
        }
        let set = self.are(&["rollup", "("]) || self.are(&["cube", "("]);
        if !set && !self.are(&["grouping", "sets"]) {
            select.group.push(self.expr()?);
            return Ok(());
        }
        select.grouping_sets = true;
        self.at += if set { 1 } else { 2 };
        self.expect("(")?;
        loop {
            self.nested(|this| this.grouping(select))?;
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")
    }

    fn outputs(&mut self) -> Parsed<Vec<Output>> {
        self.list(|this| {
            let start = this.start();
            if this.eat("*") {
                return Ok(Output {
                    value: this.made(start, ExprKind::Star(Vec::new())),
                    alias: None,
                });
            }
            let value = this.expr()?;
            let alias = if this.eat("as") {
                Some(this.any_word()?)
            } else if this.is_name(this.at) {
                Some(this.name()?)
            } else {
                None
            };
            Ok(Output { value, alias })
        })
    }

    fn order(&mut self) -> Parsed<Vec<Expr>> {
        self.list(|this| {
            let value = this.expr()?;
            if this.eat("using") {
                this.operator()?;
            } else {
                this.eat_any(&["asc", "desc"]);
            }
            if this.eat("nulls") && !this.eat_any(&["first", "last"]) {
                return this.stop();
            }
            Ok(value)
        })
    }

    // --- Tables ---

    fn from(&mut self) -> Parsed<From> {
        let mut left = self.joined()?;
        let mut joins = 0;
        loop {
            joins += 1;
            if joins > MAX_CHAIN {
                return self.stop();
            }
            let natural = self.eat("natural");
            let cross = !natural && self.eat("cross");
            if !cross && self.eat_any(&["left", "right", "full"]) {
                self.eat("outer");
                self.expect("join")?;
            } else if !cross && self.eat("inner") || cross || natural {
                self.expect("join")?;
            } else if !self.eat("join") {
                return Ok(left);
            }
            // `a join b join c on … on …`
            let right = match cross || natural {
                true => self.joined()?,
                false => {
                    let right = self.joined()?;
                    match self.is_any(&["on", "using"]) {
                        true => right,
                        false => return self.stop(),
                    }
                }
            };
            let condition = if cross {
                Condition::Cross
            } else if natural {
                Condition::Natural
            } else if self.eat("on") {
                Condition::On(self.expr()?)
            } else {
                self.expect("using")?;
                let names = self.names()?;
                // It would be one more table.
                if self.is("as") {
                    return self.stop();
                }
                Condition::Using(names)
            };
            left = From::Join(Box::new(Join {
                left,
                right,
                condition,
            }));
        }
    }

    fn joined(&mut self) -> Parsed<From> {
        let start = self.start();
        if self.is("(") && !self.starts_query(self.at) {
            self.at += 1;
            let inner = self.nested(Self::from)?;
            self.expect(")")?;
            // An alias would hide the tables inside.
            if self.is("as") || self.is_name(self.at) {
                return self.stop();
            }
            return Ok(inner);
        }
        let lateral = self.eat("lateral");
        let only = self.eat("only");
        let mut source = if self.is("(") {
            let before = self.at;
            self.at += 1;
            let inner = self.nested(Self::statement);
            match inner {
                Ok(query) if self.is(")") => {
                    self.at += 1;
                    Source::Query(query)
                }
                // `((select 1) a join b on …)`
                _ => {
                    self.at = before + 1;
                    let inner = self.nested(Self::from)?;
                    self.expect(")")?;
                    if self.is("as") || self.is_name(self.at) {
                        return self.stop();
                    }
                    return Ok(inner);
                }
            }
        } else if self.eat_all(&["rows", "from", "("]) {
            let calls = self.list(Self::table_function)?;
            self.expect(")")?;
            Source::Functions {
                calls,
                ordinality: self.eat_all(&["with", "ordinality"]),
                defined: false,
            }
        } else if self.is_call() {
            let calls = vec![self.table_function()?];
            Source::Functions {
                calls,
                ordinality: self.eat_all(&["with", "ordinality"]),
                defined: false,
            }
        } else {
            let path = self.path()?;
            if !only {
                self.eat("*");
            }
            Source::Table(path)
        };
        let (alias, columns) = self.renamed(&mut source)?;
        if self.eat("tablesample") {
            self.path()?;
            self.expect("(")?;
            self.list(Self::expr)?;
            self.expect(")")?;
            if self.eat_all(&["repeatable", "("]) {
                self.expr()?;
                self.expect(")")?;
            }
        }
        Ok(From::Item(Box::new(Item {
            source,
            alias,
            columns,
            lateral,
            range: start..self.end(),
        })))
    }

    /// Whether a function is called here instead of naming a table.
    fn is_call(&self) -> bool {
        let mut at = self.at;
        if !self.is_name(at) && !self.is_bare_function(at) {
            return false;
        }
        while self.is_at(at + 1, ".") {
            at += 2;
        }
        self.is_at(at + 1, "(") || self.is_bare_function(self.at)
    }

    fn table_function(&mut self) -> Parsed<Expr> {
        match self.primary()? {
            call if matches!(call.kind, ExprKind::Call(_)) => Ok(call),
            _ => self.stop(),
        }
    }

    /// The alias behind a table with the names of its columns.
    fn renamed(&mut self, source: &mut Source) -> Parsed<(Option<Name>, Vec<Name>)> {
        let explicit = self.eat("as");
        let is_function = matches!(source, Source::Functions { .. });
        let alias = match explicit || (self.is_name(self.at) && !self.is("set")) {
            // `from f() as (a int)`
            true if is_function && self.is("(") => None,
            true => Some(self.name()?),
            false => None,
        };
        if !self.is("(") || (alias.is_none() && !explicit) {
            return Ok((alias, Vec::new()));
        }
        if is_function && !(self.is_at(self.at + 2, ",") || self.is_at(self.at + 2, ")")) {
            self.at += 1;
            let columns = self.list(|this| {
                let name = this.name()?;
                this.type_name()?;
                if this.eat("collate") {
                    this.path()?;
                }
                Ok(name)
            })?;
            self.expect(")")?;
            if let Source::Functions { defined, .. } = source {
                *defined = true;
            }
            return Ok((alias, columns));
        }
        Ok((alias, self.names()?))
    }

    // --- Changes ---

    fn insert(&mut self, with: With) -> Parsed<Insert> {
        self.expect_all(&["insert", "into"])?;
        let table = self.path()?;
        let alias = match self.eat("as") {
            true => Some(self.name()?),
            false => None,
        };
        let mut columns = Vec::new();
        if self.is("(") && !self.starts_query(self.at) {
            self.at += 1;
            columns = self.list(Self::target)?;
            self.expect(")")?;
        }
        if self.eat("overriding") {
            if !self.eat_any(&["system", "user"]) {
                return self.stop();
            }
            self.expect("value")?;
        }
        let rows = match self.eat_all(&["default", "values"]) {
            true => None,
            false => Some(self.query()?),
        };
        let mut conflict = None;
        if self.eat_all(&["on", "conflict"]) {
            let mut found = Conflict {
                target: Vec::new(),
                set: Vec::new(),
                condition: None,
            };
            if self.eat_all(&["on", "constraint"]) {
                self.name()?;
            } else if self.eat("(") {
                found.target = self.list(|this| {
                    let value = this.expr()?;
                    // The operator class
                    if this.is_name(this.at) {
                        this.path()?;
                    }
                    Ok(value)
                })?;
                self.expect(")")?;
                if self.eat("where") {
                    found.target.push(self.expr()?);
                }
            }
            self.expect("do")?;
            if !self.eat("nothing") {
                self.expect_all(&["update", "set"])?;
                found.set = self.list(Self::assignment)?;
                if self.eat("where") {
                    found.condition = Some(self.expr()?);
                }
            }
            conflict = Some(found);
        }
        Ok(Insert {
            with,
            table,
            alias,
            columns,
            rows,
            conflict,
            duplicate: None,
            returning: self.returning()?,
        })
    }

    /// `a`, or a part of it as in `a[1]` and `a.b`.
    fn target(&mut self) -> Parsed<Name> {
        let name = self.name()?;
        loop {
            if self.eat("[") {
                self.expr()?;
                self.expect("]")?;
            } else if self.eat(".") {
                self.any_word()?;
            } else {
                return Ok(name);
            }
        }
    }

    fn assignment(&mut self) -> Parsed<Assignment> {
        let columns = match self.eat("(") {
            true => {
                let columns = self.list(Self::target)?;
                self.expect(")")?;
                columns
            }
            false => vec![self.target()?],
        };
        self.expect("=")?;
        // `(a, b) = (default, 1)`
        if columns.len() > 1 && self.is("(") && !self.starts_query(self.at) {
            let start = self.start();
            self.at += 1;
            let values = self.list(Self::value)?;
            self.expect(")")?;
            let value = self.made(start, ExprKind::Other(values));
            return Ok(Assignment { columns, value });
        }
        let value = self.value()?;
        Ok(Assignment { columns, value })
    }

    fn returning(&mut self) -> Parsed<Vec<Output>> {
        if !self.eat("returning") {
            return Ok(Vec::new());
        }
        // `with (old as o)` gives them other names.
        if self.is("with") {
            return self.stop();
        }
        self.outputs()
    }

    fn changed(&mut self) -> Parsed<Item> {
        let start = self.start();
        let only = self.eat("only");
        let mut source = Source::Table(self.path()?);
        if !only {
            self.eat("*");
        }
        let (alias, columns) = self.renamed(&mut source)?;
        if !columns.is_empty() {
            return self.stop();
        }
        Ok(Item {
            source,
            alias,
            columns,
            lateral: false,
            range: start..self.end(),
        })
    }

    /// The condition, and whether a cursor stands for it.
    fn filter(&mut self) -> Parsed<(Option<Expr>, bool)> {
        if !self.eat("where") {
            return Ok((None, false));
        }
        if self.eat_all(&["current", "of"]) {
            self.name()?;
            return Ok((None, true));
        }
        Ok((Some(self.expr()?), false))
    }

    fn update(&mut self, with: With) -> Parsed<Update> {
        let word = self.tokens[self.at].range.clone();
        self.expect("update")?;
        let target = self.changed()?;
        self.expect("set")?;
        let set = self.list(Self::assignment)?;
        let from = match self.eat("from") {
            true => self.list(Self::from)?,
            false => Vec::new(),
        };
        let end = self.end();
        let (condition, by_cursor) = self.filter()?;
        Ok(Update {
            with,
            target,
            set,
            from,
            condition,
            by_cursor,
            end,
            returning: self.returning()?,
            word,
        })
    }

    fn delete(&mut self, with: With) -> Parsed<Delete> {
        let word = self.tokens[self.at].range.clone();
        self.expect_all(&["delete", "from"])?;
        let target = self.changed()?;
        let from = match self.eat("using") {
            true => self.list(Self::from)?,
            false => Vec::new(),
        };
        let end = self.end();
        let (condition, by_cursor) = self.filter()?;
        Ok(Delete {
            with,
            target,
            from,
            condition,
            by_cursor,
            end,
            returning: self.returning()?,
            word,
        })
    }

    // --- Expressions ---

    fn made(&self, start: usize, kind: ExprKind) -> Expr {
        Expr {
            kind,
            range: start..self.end(),
        }
    }

    fn expr(&mut self) -> Parsed<Expr> {
        self.bound(Bind::Or)
    }

    /// An expression whose operators bind at least this strongly.
    fn bound(&mut self, least: Bind) -> Parsed<Expr> {
        self.nested(|this| this.operators(least))
    }

    fn operators(&mut self, least: Bind) -> Parsed<Expr> {
        let start = self.start();
        let mut left = self.prefix()?;
        for _ in 0..MAX_CHAIN {
            let Some(next) = self.infix(start, left, least)? else {
                return self.stop();
            };
            left = match next {
                Next::More(expr) => expr,
                Next::Done(expr) => return Ok(expr),
            };
        }
        self.stop()
    }

    fn prefix(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.eat("not") {
            let inner = self.bound(Bind::Not)?;
            return Ok(self.made(start, ExprKind::Other(vec![inner])));
        }
        if self.is_operator() {
            let operator = self.operator()?;
            let least = match operator.as_str() {
                "+" | "-" => Bind::Sign,
                _ => Bind::Sum,
            };
            let inner = self.bound(least)?;
            return Ok(self.made(start, ExprKind::Other(vec![inner])));
        }
        let value = self.primary()?;
        self.postfix(start, value)
    }

    /// What can follow a value directly.
    fn postfix(&mut self, start: usize, mut value: Expr) -> Parsed<Expr> {
        for _ in 0..MAX_CHAIN {
            if self.are(&[":", ":"]) && self.touches(self.at + 1) {
                self.at += 2;
                self.type_name()?;
                value = self.made(start, ExprKind::Cast(Box::new(value)));
            } else if self.eat("[") {
                let mut parts = vec![value];
                if !self.is(":") {
                    parts.push(self.expr()?);
                }
                if self.eat(":") && !self.is("]") {
                    parts.push(self.expr()?);
                }
                self.expect("]")?;
                value = self.made(start, ExprKind::Other(parts));
            } else if self.is(".") && (self.is_at(self.at - 1, ")") || self.is_at(self.at - 1, "]"))
            {
                self.at += 1;
                if !self.eat("*") {
                    self.any_word()?;
                }
                value = self.made(start, ExprKind::Other(vec![value]));
            } else if self.eat("collate") {
                self.path()?;
                value = self.made(start, ExprKind::Other(vec![value]));
            } else {
                return Ok(value);
            }
        }
        self.stop()
    }

    fn is_operator(&self) -> bool {
        self.are(&["operator", "("])
            || (self.kind(self.at) == Some(TokenKind::Symbol)
                && "+-*/<>=~!@#%^&|`?".contains(self.text(self.at)))
    }

    /// Reads as many characters as belong to one operator.
    fn operator(&mut self) -> Parsed<String> {
        if self.eat_all(&["operator", "("]) {
            while self.is_name(self.at) && self.is_at(self.at + 1, ".") {
                self.at += 2;
            }
            let operator = self.operator()?;
            self.expect(")")?;
            return Ok(operator);
        }
        let first = self.at;
        while self.is_operator() && (self.at == first || self.touches(self.at)) {
            self.at += 1;
        }
        if self.at == first {
            return self.stop();
        }
        // `=-` is two operators: only some can end in a sign.
        let special = (first..self.at).any(|at| "~!@#%^&|`?".contains(self.text(at)));
        while !special && self.at > first + 1 && "+-".contains(self.text(self.at - 1)) {
            self.at -= 1;
        }
        Ok((first..self.at).map(|at| self.text(at)).collect())
    }

    /// Goes on with the operator behind a value, if it binds strongly enough.
    fn infix(&mut self, start: usize, left: Expr, least: Bind) -> Parsed<Option<Next>> {
        let more = |this: &Self, kind| Ok(Some(Next::More(this.made(start, kind))));
        let done = |left| Ok(Some(Next::Done(left)));
        if self.is("or") {
            if least > Bind::Or {
                return done(left);
            }
            let mut parts = vec![left];
            while self.eat("or") {
                parts.push(self.bound(Bind::And)?);
            }
            return more(self, ExprKind::Other(parts));
        }
        if self.is("and") {
            if least > Bind::And {
                return done(left);
            }
            let mut parts = vec![left];
            while self.eat("and") {
                parts.push(self.bound(Bind::Not)?);
            }
            return more(self, ExprKind::And(parts));
        }
        if self.is("is") {
            if least > Bind::Is {
                return done(left);
            }
            self.at += 1;
            self.eat("not");
            let mut parts = vec![left];
            if self.eat_all(&["distinct", "from"]) {
                parts.push(self.bound(Bind::Compare)?);
            } else if self.eat("json") {
                self.eat_any(&["value", "scalar", "array", "object"]);
                if self.eat_any(&["with", "without"]) {
                    self.expect("unique")?;
                    self.eat("keys");
                }
            } else {
                self.eat_any(&["nfc", "nfd", "nfkc", "nfkd"]);
                if !self.eat_any(&["null", "true", "false", "unknown", "document", "normalized"]) {
                    return self.stop();
                }
            }
            return more(self, ExprKind::Other(parts));
        }
        if self.is_any(&["isnull", "notnull"]) {
            if least > Bind::Is {
                return done(left);
            }
            self.at += 1;
            return more(self, ExprKind::Other(vec![left]));
        }
        let negated = usize::from(self.is("not"));
        let word = |this: &Self, word: &str| this.is_at(this.at + negated, word);
        if ["between", "in", "like", "ilike", "similar"]
            .iter()
            .any(|it| word(self, it))
        {
            if least > Bind::Range {
                return done(left);
            }
            self.at += negated;
            let mut parts = vec![left];
            if self.eat("between") {
                self.eat_any(&["symmetric", "asymmetric"]);
                parts.push(self.bound(Bind::Other)?);
                self.expect("and")?;
                parts.push(self.bound(Bind::Other)?);
            } else if self.eat("in") {
                // `in :ids`
                match self.is("(") {
                    true => parts.push(self.in_parentheses()?),
                    false => parts.push(self.parameter()?),
                }
            } else {
                if self.eat("similar") {
                    self.expect("to")?;
                } else {
                    self.at += 1;
                }
                match self.is_quantified() {
                    true => {
                        self.at += 1;
                        parts.push(self.in_parentheses()?);
                    }
                    false => parts.push(self.bound(Bind::Other)?),
                }
                if self.eat("escape") {
                    parts.push(self.bound(Bind::Other)?);
                }
            }
            return more(self, ExprKind::Other(parts));
        }
        if self.is("overlaps") {
            if least > Bind::Range {
                return done(left);
            }
            self.at += 1;
            let right = self.bound(Bind::Other)?;
            return more(self, ExprKind::Other(vec![left, right]));
        }
        if self.is("at") {
            if least > Bind::Sign {
                return done(left);
            }
            if self.eat_all(&["at", "local"]) {
                return more(self, ExprKind::Other(vec![left]));
            }
            if !self.eat_all(&["at", "time", "zone"]) {
                return done(left);
            }
            let right = self.bound(Bind::Sign)?;
            return more(self, ExprKind::Other(vec![left, right]));
        }
        if !self.is_operator() {
            return done(left);
        }
        let before = self.at;
        let operator = self.operator()?;
        // The next one has to bind more strongly, so that `a - b - c` works.
        let (own, next) = match operator.as_str() {
            "=" | "<" | ">" | "<=" | ">=" | "<>" | "!=" => (Bind::Compare, Bind::Range),
            "+" | "-" => (Bind::Sum, Bind::Product),
            "*" | "/" | "%" => (Bind::Product, Bind::Power),
            "^" => (Bind::Power, Bind::Sign),
            _ => (Bind::Other, Bind::Sum),
        };
        if least > own {
            self.at = before;
            return done(left);
        }
        if self.is_quantified() {
            self.at += 1;
            let right = self.in_parentheses()?;
            return more(self, ExprKind::Other(vec![left, right]));
        }
        let right = self.bound(next)?;
        more(self, ExprKind::Binary(operator, Box::new((left, right))))
    }

    /// `any (…)`, `all (…)`
    fn is_quantified(&self) -> bool {
        self.is_any(&["any", "some", "all"]) && self.is_at(self.at + 1, "(")
    }

    /// A query or a list of values.
    fn in_parentheses(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.starts_query(self.at) {
            let before = self.at;
            self.at += 1;
            if let Ok(query) = self.nested(Self::query)
                && self.eat(")")
            {
                let query = Box::new(Statement::Query(query));
                return Ok(self.made(start, ExprKind::Query(query)));
            }
            // `((select 1), 2)`
            self.at = before;
        }
        self.expect("(")?;
        let mut values = self.list(Self::expr)?;
        self.expect(")")?;
        match values.pop() {
            // The parentheses belong to it, but it stays what it is.
            Some(value) if values.is_empty() => Ok(self.made(start, value.kind)),
            Some(value) => {
                values.push(value);
                Ok(self.made(start, ExprKind::Other(values)))
            }
            None => self.stop(),
        }
    }

    /// `:name`, `${name}`, or `$1`
    fn parameter(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.eat_kind(TokenKind::Parameter) {
            return Ok(self.made(start, ExprKind::Constant));
        }
        if self.is(":")
            && self.touches(self.at + 1)
            && matches!(
                self.kind(self.at + 1),
                Some(TokenKind::Word | TokenKind::String | TokenKind::QuotedIdentifier)
            )
        {
            self.at += 2;
            return Ok(self.made(start, ExprKind::Constant));
        }
        if self.are(&["$", "{"]) {
            while !self.done() && !self.eat("}") {
                self.at += 1;
            }
            return Ok(self.made(start, ExprKind::Constant));
        }
        self.stop()
    }

    fn is_bare_function(&self, at: usize) -> bool {
        self.kind(at) == Some(TokenKind::Word) && {
            let word = self.text(at).to_ascii_lowercase();
            self.grammar.bare_functions.contains(&word.as_str())
        }
    }

    fn primary(&mut self) -> Parsed<Expr> {
        let start = self.start();
        match self.kind(self.at) {
            Some(TokenKind::String) => {
                self.strings();
                return Ok(self.made(start, ExprKind::Constant));
            }
            Some(TokenKind::Number) => {
                let number = self.text(self.at).parse();
                self.at += 1;
                let kind = number.map_or(ExprKind::Constant, ExprKind::Number);
                return Ok(self.made(start, kind));
            }
            Some(TokenKind::Symbol) if self.is("(") => return self.in_parentheses(),
            Some(TokenKind::Symbol | TokenKind::Parameter) => return self.parameter(),
            Some(TokenKind::Word | TokenKind::QuotedIdentifier) => {}
            Some(TokenKind::Comment | TokenKind::Semicolon) | None => return self.stop(),
        }
        if self.eat("null") {
            return Ok(self.made(start, ExprKind::Null));
        }
        if self.eat_any(&["true", "false"]) {
            return Ok(self.made(start, ExprKind::Constant));
        }
        if self.eat("case") {
            return self.case(start);
        }
        if self.is_at(self.at + 1, "(") {
            if self.eat("exists") {
                self.at += 1;
                let query = self.nested(Self::query)?;
                self.expect(")")?;
                let query = Box::new(Statement::Query(query));
                return Ok(self.made(start, ExprKind::Exists(query)));
            }
            if self.eat_all(&["cast", "("]) {
                let value = self.expr()?;
                self.expect("as")?;
                self.type_name()?;
                self.expect(")")?;
                return Ok(self.made(start, ExprKind::Cast(Box::new(value))));
            }
            if self.eat_all(&["array", "("]) {
                let query = self.nested(Self::query)?;
                self.expect(")")?;
                let kind = ExprKind::Query(Box::new(Statement::Query(query)));
                let query = self.made(start, kind);
                return Ok(self.made(start, ExprKind::Other(vec![query])));
            }
            if self.eat_all(&["row", "("]) {
                let mut values = Vec::new();
                if !self.is(")") {
                    values = self.list(Self::argument)?;
                }
                self.expect(")")?;
                return Ok(self.made(start, ExprKind::Other(values)));
            }
        }
        if self.is("array") && self.is_at(self.at + 1, "[") {
            self.at += 1;
            let values = self.array()?;
            return Ok(self.made(start, ExprKind::Other(values)));
        }
        if self.is("interval") {
            let before = self.at;
            self.at += 1;
            if self.eat("(") {
                self.at += 1;
                self.expect(")")?;
            }
            if self.eat_kind(TokenKind::String) {
                self.interval_fields();
                return Ok(self.made(start, ExprKind::Constant));
            }
            self.at = before;
        }
        if self.is_bare_function(self.at) {
            let name = self.any_word()?;
            // `current_timestamp(3)`, `current_schema()`
            if self.eat("(") {
                self.eat_kind(TokenKind::Number);
                self.expect(")")?;
            }
            let call = Call {
                path: vec![name],
                arguments: Vec::new(),
                extra: Vec::new(),
                over: false,
                special: true,
            };
            return Ok(self.made(start, ExprKind::Call(Box::new(call))));
        }
        // `date '2020-01-01'`, `timestamp with time zone '…'`
        let before = self.at;
        if self.type_name().is_ok() && self.kind(self.at) == Some(TokenKind::String) {
            self.at += 1;
            return Ok(self.made(start, ExprKind::Constant));
        }
        self.at = before;
        let path = match self.is_any(&["left", "right"]) && self.is_at(self.at + 1, "(") {
            true => vec![self.any_word()?],
            false => self.path()?,
        };
        if self.eat_all(&[".", "*"]) {
            return Ok(self.made(start, ExprKind::Star(path)));
        }
        if !self.eat("(") {
            return Ok(self.made(start, ExprKind::Column(path)));
        }
        self.call(start, path)
    }

    /// Strings with a line break between them are one.
    fn strings(&mut self) {
        self.at += 1;
        while self.kind(self.at) == Some(TokenKind::String)
            && self.sql[self.end()..self.start()].contains('\n')
        {
            self.at += 1;
        }
    }

    fn array(&mut self) -> Parsed<Vec<Expr>> {
        self.expect("[")?;
        if self.eat("]") {
            return Ok(Vec::new());
        }
        let values = self.list(|this| {
            if !this.is("[") {
                return this.expr();
            }
            let start = this.start();
            let inner = this.nested(Self::array)?;
            Ok(this.made(start, ExprKind::Other(inner)))
        })?;
        self.expect("]")?;
        Ok(values)
    }

    fn case(&mut self, start: usize) -> Parsed<Expr> {
        let mut parts = Vec::new();
        if !self.is("when") {
            parts.push(self.expr()?);
        }
        while self.eat("when") {
            parts.push(self.expr()?);
            self.expect("then")?;
            parts.push(self.expr()?);
        }
        if self.eat("else") {
            parts.push(self.expr()?);
        }
        self.expect("end")?;
        Ok(self.made(start, ExprKind::Other(parts)))
    }

    /// `x`, `*`, `t.*`, `variadic x`, or `name => x`
    fn argument(&mut self) -> Parsed<Expr> {
        self.eat("variadic");
        let named = self.is_name(self.at)
            && (self.is_at(self.at + 1, "=") && self.is_at(self.at + 2, ">")
                || self.is_at(self.at + 1, ":") && self.is_at(self.at + 2, "="))
            && self.touches(self.at + 2);
        if named {
            self.at += 3;
        }
        self.expr()
    }

    /// Behind the opening parenthesis of a function.
    fn call(&mut self, start: usize, path: Vec<Name>) -> Parsed<Expr> {
        let word = match path.as_slice() {
            [name] if !name.quoted => name.text.clone(),
            _ => String::new(),
        };
        let special = self.grammar.special_functions.contains(&word.as_str());
        let mut call = Call {
            path,
            arguments: Vec::new(),
            extra: Vec::new(),
            over: false,
            special,
        };
        let separators: &[&str] = match word.as_str() {
            "extract" => {
                // The field is a word or a string.
                self.at += 1;
                self.expect("from")?;
                &[]
            }
            "position" => &["in"],
            "overlay" => &["placing", "from", "for"],
            "substring" => &["from", "for", "similar", "escape"],
            "trim" => {
                self.eat_any(&["both", "leading", "trailing"]);
                self.eat("from");
                &["from"]
            }
            _ => &[],
        };
        if self.eat("*") {
            self.expect(")")?;
        } else if !self.eat(")") {
            if !self.eat("distinct") {
                self.eat("all");
            }
            loop {
                // `position(a in b)` takes no operators as weak as `in`.
                let argument = match word == "position" {
                    true => self.bound(Bind::Other)?,
                    false => self.argument()?,
                };
                call.arguments.push(argument);
                if !self.eat(",") && !self.eat_any(separators) {
                    break;
                }
            }
            if self.eat_all(&["order", "by"]) {
                call.extra.extend(self.order()?);
            }
            self.expect(")")?;
        }
        if self.eat_all(&["within", "group", "(", "order", "by"]) {
            call.extra.extend(self.order()?);
            self.expect(")")?;
        }
        if self.eat_all(&["filter", "(", "where"]) {
            call.extra.push(self.expr()?);
            self.expect(")")?;
        }
        if self.is("over") && (self.is_at(self.at + 1, "(") || self.is_name(self.at + 1)) {
            self.at += 1;
            call.over = true;
            if self.is("(") {
                call.extra.extend(self.window()?);
            } else {
                self.name()?;
            }
        }
        Ok(self.made(start, ExprKind::Call(Box::new(call))))
    }

    /// `(partition by … order by … rows …)`
    fn window(&mut self) -> Parsed<Vec<Expr>> {
        self.expect("(")?;
        let mut parts = Vec::new();
        if self.is_name(self.at)
            && !self.are(&["partition", "by"])
            && !self.is_any(&["rows", "range", "groups"])
        {
            self.at += 1;
        }
        if self.eat_all(&["partition", "by"]) {
            parts.extend(self.list(Self::expr)?);
        }
        if self.eat_all(&["order", "by"]) {
            parts.extend(self.order()?);
        }
        if self.eat_any(&["rows", "range", "groups"]) {
            if self.eat("between") {
                parts.extend(self.frame_end()?);
                self.expect("and")?;
            }
            parts.extend(self.frame_end()?);
            if self.eat("exclude") {
                let known = self.eat_all(&["current", "row"])
                    || self.eat_all(&["no", "others"])
                    || self.eat_any(&["group", "ties"]);
                if !known {
                    return self.stop();
                }
            }
        }
        self.expect(")")?;
        Ok(parts)
    }

    fn frame_end(&mut self) -> Parsed<Option<Expr>> {
        if self.eat_all(&["current", "row"]) {
            return Ok(None);
        }
        let distance = match self.eat("unbounded") {
            true => None,
            false => Some(self.bound(Bind::Other)?),
        };
        match self.eat_any(&["preceding", "following"]) {
            true => Ok(distance),
            false => self.stop(),
        }
    }

    // --- Types ---

    fn interval_fields(&mut self) {
        const FIELDS: &[&str] = &["year", "month", "day", "hour", "minute", "second"];
        if self.eat_any(FIELDS) && self.eat("to") {
            self.eat_any(FIELDS);
        }
        if self.is_at(self.at.wrapping_sub(1), "second") && self.eat("(") {
            self.at += 1;
            self.eat(")");
        }
    }

    fn type_name(&mut self) -> Parsed<Range<usize>> {
        let start = self.start();
        self.eat("setof");
        let first = self.text(self.at).to_ascii_lowercase();
        self.path()?;
        match first.as_str() {
            "double" => self.expect("precision")?,
            "national" => {
                self.at += 1;
                self.eat("varying");
            }
            "character" | "char" | "bit" | "nchar" => {
                self.eat("varying");
            }
            "interval" => self.interval_fields(),
            _ => {}
        }
        if self.eat("(") {
            self.list(|this| match this.kind(this.at) {
                Some(TokenKind::Number | TokenKind::Word | TokenKind::String) => {
                    this.at += 1;
                    Ok(())
                }
                // `numeric(3, -2)`
                Some(TokenKind::Symbol) if this.is("-") => {
                    this.at += 2;
                    Ok(())
                }
                _ => this.stop(),
            })?;
            self.expect(")")?;
        }
        if matches!(first.as_str(), "timestamp" | "time")
            && (self.are(&["with", "time", "zone"]) || self.are(&["without", "time", "zone"]))
        {
            self.at += 3;
        }
        self.eat("array");
        while self.is("[")
            && (self.is_at(self.at + 1, "]")
                || (self.kind(self.at + 1) == Some(TokenKind::Number)
                    && self.is_at(self.at + 2, "]")))
        {
            self.at += if self.is_at(self.at + 1, "]") { 2 } else { 3 };
        }
        Ok(start..self.end())
    }
}

enum Next {
    More(Expr),
    Done(Expr),
}
