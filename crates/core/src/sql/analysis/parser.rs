use std::ops::Range;

use super::{
    Analysis, Clause, ClauseSpan, Cte, Name, OutputColumn, OutputValue, Reference, ReferenceKind,
    Scope, ScopeId, ScopeKind, Source, SourceKind,
};
use crate::dialect::{Dialect, Token, TokenKind, tokens};

/// Deeper nesting than anybody writes, but not than the stack can take.
const MAX_DEPTH: usize = 100;

/// Reads the statement in `range`, for example [`Statement::range`]. The range
/// may be longer than the statement: its last scopes reach to the end of it.
///
/// [`Statement::range`]: crate::dialect::Statement::range
pub fn analyze(sql: &str, range: Range<usize>, dialect: &dyn Dialect) -> Analysis {
    let text = &sql[range.clone()];
    let tokens = tokens(text, dialect.lex_rules())
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| Token {
            range: range.start + token.range.start..range.start + token.range.end,
            ..token
        })
        .collect();
    let mut parser = Parser {
        sql,
        dialect,
        mysql: dialect.lex_rules().mysql,
        sqlite: dialect.lex_rules().sqlite,
        tokens,
        at: 0,
        end: range.end,
        depth: 0,
        analysis: Analysis {
            ignores_case: dialect.ignores_case(),
            ..Analysis::default()
        },
    };
    parser.statement(None, range.start, true);
    // Whatever is left, such as a second statement without a semicolon.
    while parser.at < parser.tokens.len() {
        if parser.kind(parser.at) == Some(TokenKind::Semicolon) {
            parser.at += 1;
            continue;
        }
        let before = parser.at;
        parser.statement(None, parser.position(), true);
        if parser.at == before {
            parser.at += 1;
        }
    }
    parser
        .analysis
        .references
        .sort_by_key(|name| (name.range.start, name.range.end));
    parser.analysis
}

struct Parser<'a> {
    sql: &'a str,
    dialect: &'a dyn Dialect,
    /// See [`LexRules::mysql`](crate::dialect::LexRules::mysql).
    mysql: bool,
    /// See [`LexRules::sqlite`](crate::dialect::LexRules::sqlite).
    sqlite: bool,
    tokens: Vec<Token>,
    at: usize,
    end: usize,
    depth: usize,
    analysis: Analysis,
}

/// Words that start a new part of a statement when they stand alone.
const CLAUSES: &[&str] = &[
    "select",
    "from",
    "where",
    "group",
    "having",
    "window",
    "order",
    "limit",
    "offset",
    "fetch",
    "union",
    "intersect",
    "except",
    "returning",
    "on",
    "using",
    "join",
    "left",
    "right",
    "inner",
    "full",
    "cross",
    "natural",
    "into",
    "for",
];

/// Words of MySQL between the start of a statement and its tables or columns.
const MODIFIERS: &[&str] = &[
    "low_priority",
    "high_priority",
    "delayed",
    "quick",
    "ignore",
    "distinctrow",
    "straight_join",
    "sql_small_result",
    "sql_big_result",
    "sql_buffer_result",
    "sql_cache",
    "sql_no_cache",
    "sql_calc_found_rows",
];

/// Words of MySQL that are only special behind certain others.
const FOLLOWERS: &[(&str, &[&str])] = &[
    ("share", &["in"]),
    ("mode", &["share", "boolean", "language"]),
    ("boolean", &["in"]),
    ("language", &["natural"]),
    ("expansion", &["query"]),
    ("query", &["with"]),
    ("rollup", &["with"]),
];

const UNITS: &[&str] = &[
    "microsecond",
    "second",
    "minute",
    "hour",
    "day",
    "week",
    "month",
    "quarter",
    "year",
];

impl Parser<'_> {
    fn text(&self, at: usize) -> &str {
        self.tokens
            .get(at)
            .map_or("", |token| &self.sql[token.range.clone()])
    }

    fn kind(&self, at: usize) -> Option<TokenKind> {
        self.tokens.get(at).map(|token| token.kind)
    }

    /// Where the next token starts, or the end.
    fn position(&self) -> usize {
        self.tokens
            .get(self.at)
            .map_or(self.end, |token| token.range.start)
    }

    /// Where the last token ended.
    fn before(&self) -> usize {
        let last = self.at.checked_sub(1).and_then(|at| self.tokens.get(at));
        last.map_or(0, |token| token.range.end)
    }

    fn is_at(&self, at: usize, word: &str) -> bool {
        self.text(at).eq_ignore_ascii_case(word) && self.kind(at) != Some(TokenKind::String)
    }

    fn is(&self, word: &str) -> bool {
        self.is_at(self.at, word)
    }

    fn is_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.is(word))
    }

    fn next_is(&self, word: &str) -> bool {
        self.is_at(self.at + 1, word)
    }

    fn eat(&mut self, word: &str) -> bool {
        let found = self.is(word);
        self.at += usize::from(found);
        found
    }

    /// The name of a variable, if it is typed already.
    fn skip_name(&mut self) {
        use TokenKind::{QuotedIdentifier, String, Word};
        let is_name = matches!(self.kind(self.at), Some(Word | QuotedIdentifier | String));
        self.at += usize::from(is_name);
    }

    fn done(&self) -> bool {
        self.at >= self.tokens.len()
    }

    fn is_reserved(&self, at: usize) -> bool {
        self.kind(at) == Some(TokenKind::Word)
            && self
                .dialect
                .keyword(self.text(at))
                .is_some_and(|keyword| keyword.reserved)
    }

    /// Whether a name can start or go on here.
    fn is_name(&self, at: usize) -> bool {
        match self.kind(at) {
            Some(TokenKind::QuotedIdentifier) => true,
            Some(TokenKind::Word) => !self.is_reserved(at),
            _ => false,
        }
    }

    fn name(&mut self) -> Option<Name> {
        if !self.is_name(self.at) {
            return None;
        }
        let token = self.tokens.get(self.at)?.clone();
        self.at += 1;
        let text = &self.sql[token.range.clone()];
        let quoted = token.kind == TokenKind::QuotedIdentifier;
        Some(Name {
            text: match quoted {
                true => unquote(text),
                false => self.dialect.fold(text),
            },
            quoted,
            range: token.range,
        })
    }

    /// `a.b.c`. Behind a dot even a reserved word is a name, but only if it
    /// follows directly: in `select a. from t` something is still missing.
    fn path(&mut self) -> Vec<Name> {
        let mut path: Vec<Name> = self.name().into_iter().collect();
        while !path.is_empty() && self.is(".") {
            let dot = self.tokens[self.at].range.end;
            self.at += 1;
            if self.is_reserved(self.at) && self.position() == dot {
                let range = self.tokens[self.at].range.clone();
                path.push(Name {
                    text: self.dialect.fold(&self.sql[range.clone()]),
                    quoted: false,
                    range,
                });
                self.at += 1;
                continue;
            }
            match self.name() {
                Some(name) => path.push(name),
                None => break,
            }
        }
        path
    }

    fn refer(&mut self, kind: ReferenceKind, path: &[Name], scope: ScopeId) {
        if let (Some(first), Some(last)) = (path.first(), path.last()) {
            self.analysis.references.push(Reference {
                kind,
                path: path.to_vec(),
                scope,
                range: first.range.start..last.range.end,
            });
        }
    }

    fn open(
        &mut self,
        kind: ScopeKind,
        parent: Option<ScopeId>,
        start: usize,
        correlated: bool,
    ) -> ScopeId {
        self.analysis.scopes.push(Scope {
            parent,
            range: start..self.end,
            kind,
            correlated,
            ctes: Vec::new(),
            sources: Vec::new(),
            output: Vec::new(),
            clauses: Vec::new(),
        });
        ScopeId(self.analysis.scopes.len() - 1)
    }

    fn scope(&mut self, id: ScopeId) -> &mut Scope {
        &mut self.analysis.scopes[id.0]
    }

    fn close(&mut self, id: ScopeId) {
        let end = self.position();
        let scope = self.scope(id);
        scope.range.end = end;
        if let Some(last) = scope.clauses.last_mut() {
            last.range.end = end;
        }
    }

    /// Notes that a clause starts at the next token.
    fn clause(&mut self, id: ScopeId, clause: Clause) {
        let start = self.position();
        let end = self.end;
        let scope = self.scope(id);
        if let Some(last) = scope.clauses.last_mut() {
            last.range.end = start;
        }
        scope.clauses.push(ClauseSpan {
            clause,
            range: start..end,
        });
    }

    fn starts_query(&self, at: usize) -> bool {
        // No further than queries are followed, or a long row of parentheses
        // is walked along once for each of them.
        let last = at + MAX_DEPTH;
        let mut at = at;
        while self.is_at(at, "(") && at < last {
            at += 1;
        }
        self.is_at(at, "select")
            || (self.is_at(at, "with")
                && !self.is_at(at + 1, "(")
                && !(self.mysql && self.is_any_at(at + 1, &["rollup", "query"]))
                // `timestamp with time zone`, `fetch first row with ties`
                && !self.is_any_at(at + 1, &["time", "ties", "ordinality"]))
            || (self.is_at(at, "values") && self.is_at(at + 1, "("))
            || (self.is_at(at, "insert") && self.is_at(at + 1, "into"))
            || (self.mysql
                && self.is_any_at(at, &["insert", "replace"])
                && self.is_any_at(at + 1, &["into", "ignore", "low_priority", "delayed"]))
            || (self.sqlite
                && self.is_any_at(at, &["insert", "replace"])
                && self.is_any_at(at + 1, &["into", "or"]))
            || (self.sqlite && self.is_at(at, "update") && self.is_at(at + 1, "or"))
            || (self.is_at(at, "delete") && self.is_at(at + 1, "from"))
            || (self.is_at(at, "update") && self.is_name(at + 1) && !self.is_at(at + 1, "set"))
            || (self.is_at(at, "table") && self.is_name(at + 1))
    }

    /// One statement or query, up to a parenthesis that closes it or the end.
    /// Returns the scope that says which columns it has.
    fn statement(&mut self, parent: Option<ScopeId>, start: usize, correlated: bool) -> ScopeId {
        if self.depth > MAX_DEPTH {
            // Whatever is nested this deeply is left unread.
            let id = self.open(ScopeKind::Other, parent, start, correlated);
            self.at = self.tokens.len();
            self.close(id);
            return id;
        }
        self.depth += 1;
        let first = self.statement_inside(parent, start, correlated);
        // The parts of a `union` get scopes of their own, side by side.
        while self.is_any(&["union", "intersect", "except"]) {
            self.at += 1;
            if !self.eat("all") {
                self.eat("distinct");
            }
            if !self.starts_query(self.at) {
                break;
            }
            self.statement_inside(parent, self.position(), correlated);
        }
        self.depth -= 1;
        first
    }

    fn statement_inside(
        &mut self,
        parent: Option<ScopeId>,
        start: usize,
        correlated: bool,
    ) -> ScopeId {
        if self.is("with") {
            return self.with(parent, start, correlated);
        }
        if self.is("(") && self.starts_query(self.at) && self.depth < MAX_DEPTH {
            // `(select 1) union (select 2)`
            self.at += 1;
            let first = self.statement(parent, self.before(), correlated);
            self.eat(")");
            return first;
        }
        let explains = self.mysql
            && self.is_any(&["describe", "desc", "analyze"])
            && self.starts_query(self.at + 1);
        if self.is("explain") || explains {
            let id = self.open(ScopeKind::Other, parent, start, correlated);
            self.clause(id, Clause::Other);
            self.at += 1;
            while !self.done() && !self.starts_query(self.at) && !self.is("merge") {
                self.at += 1;
            }
            if !self.done() {
                self.statement(Some(id), self.position(), false);
            }
            self.close(id);
            return id;
        }
        let kind = match () {
            () if self.is("select") => ScopeKind::Select,
            () if self.is("values") => ScopeKind::Values,
            () if self.is("insert") => ScopeKind::Insert,
            () if (self.mysql || self.sqlite) && self.is("replace") => ScopeKind::Insert,
            () if self.is("update") => ScopeKind::Update,
            () if self.is("delete") => ScopeKind::Delete,
            () if self.is("merge") => ScopeKind::Merge,
            () if self.is("table") && self.is_name(self.at + 1) => ScopeKind::Select,
            () => ScopeKind::Other,
        };
        let id = self.open(kind, parent, start, correlated);
        match kind {
            ScopeKind::Select if self.is("table") => {
                self.clause(id, Clause::From);
                self.at += 1;
                self.table(id);
                self.output_star(id);
                self.clauses(id);
            }
            ScopeKind::Select => self.clauses(id),
            ScopeKind::Values => {
                self.clause(id, Clause::Values);
                self.at += 1;
                self.expressions(id, false);
                self.clauses(id);
            }
            ScopeKind::Insert => self.insert(id),
            ScopeKind::Update => {
                self.clause(id, Clause::Target);
                self.at += 1;
                self.eat("only");
                self.modifiers();
                match self.mysql {
                    true => self.from(id),
                    false => self.table(id),
                }
                self.clauses(id);
            }
            ScopeKind::Delete => {
                self.clause(id, Clause::Target);
                self.at += 1;
                self.modifiers();
                if self.mysql && !self.is("from") {
                    // `delete a, b from a join b on …`
                    self.targets(id);
                    self.clauses(id);
                    self.close(id);
                    return id;
                }
                self.eat("from");
                self.eat("only");
                self.table(id);
                self.clauses(id);
            }
            ScopeKind::Merge => {
                self.clause(id, Clause::Into);
                self.at += 1;
                self.eat("into");
                self.eat("only");
                self.table(id);
                self.clauses(id);
            }
            ScopeKind::With | ScopeKind::Other => self.other(id),
        }
        self.close(id);
        id
    }

    fn modifiers(&mut self) {
        while self.mysql && self.is_any(MODIFIERS) {
            self.at += 1;
        }
        let ways = ["abort", "fail", "ignore", "replace", "rollback"];
        if self.sqlite && self.is("or") && self.is_any_at(self.at + 1, &ways) {
            self.at += 2;
        }
    }

    /// The names of tables that `from` explains later.
    fn targets(&mut self, id: ScopeId) {
        loop {
            let path = self.path();
            if !path.is_empty() {
                self.refer(ReferenceKind::Table, &path, id);
            }
            // `a.*`
            self.eat("*");
            if !self.eat(",") {
                break;
            }
        }
    }

    fn with(&mut self, parent: Option<ScopeId>, start: usize, correlated: bool) -> ScopeId {
        let id = self.open(ScopeKind::With, parent, start, correlated);
        self.clause(id, Clause::With);
        self.at += 1;
        let recursive = self.eat("recursive");
        while let Some(name) = self.name() {
            let columns = self.name_list();
            let cte = Cte {
                range: name.range.clone(),
                name,
                columns,
                scope: None,
                recursive,
            };
            let ix = self.scope(id).ctes.len();
            self.scope(id).ctes.push(cte);
            self.eat("as");
            self.eat("not");
            self.eat("materialized");
            let mut body = None;
            if self.eat("(") {
                if self.depth < MAX_DEPTH {
                    body = Some(self.statement(Some(id), self.before(), false));
                }
                self.close_parenthesis();
            }
            let end = self.before();
            let cte = &mut self.scope(id).ctes[ix];
            cte.scope = body;
            cte.range.end = end;
            while !self.done()
                && !self.is(",")
                && !self.is(")")
                && !self.starts_query(self.at)
                && !self.is("merge")
            {
                self.at += 1;
            }
            if !self.eat(",") {
                break;
            }
        }
        if self.done() || self.is(")") {
            self.close(id);
            return id;
        }
        let main = self.statement(Some(id), self.position(), true);
        self.close(id);
        main
    }

    /// Goes behind the parenthesis that closes the current one.
    fn close_parenthesis(&mut self) {
        let mut depth = 0;
        while !self.done() {
            if self.is("(") {
                depth += 1;
            } else if self.is(")") {
                if depth == 0 {
                    self.at += 1;
                    return;
                }
                depth -= 1;
            }
            self.at += 1;
        }
    }

    /// `(a, b, c)`, or nothing.
    fn name_list(&mut self) -> Vec<Name> {
        let mut names = Vec::new();
        if self.is("(") {
            self.at += 1;
            while !self.done() && !self.is(")") {
                match self.name() {
                    Some(name) => names.push(name),
                    None => self.at += 1,
                }
            }
            self.eat(")");
        }
        names
    }

    /// `(a, b)`, or `(a integer, b numeric(10, 2))` behind a function.
    fn column_definitions(&mut self) -> Vec<Name> {
        let mut names = Vec::new();
        if self.eat("(") {
            loop {
                names.extend(self.name());
                while !self.done() && !self.is(",") && !self.is(")") {
                    match self.eat("(") {
                        true => self.close_parenthesis(),
                        false => self.at += 1,
                    }
                }
                if !self.eat(",") {
                    break;
                }
            }
            self.eat(")");
        }
        names
    }

    /// `for no key update of t nowait`
    fn locking(&mut self, id: ScopeId) {
        self.at += 1;
        while self.is_any(&["no", "key", "update", "share"]) {
            self.at += 1;
        }
        if self.eat("of") {
            loop {
                let path = self.path();
                self.refer(ReferenceKind::Table, &path, id);
                if !self.eat(",") {
                    break;
                }
            }
        }
    }

    fn insert(&mut self, id: ScopeId) {
        self.clause(id, Clause::Into);
        self.at += 1;
        self.modifiers();
        self.eat("into");
        self.table(id);
        if self.is("(") && !self.starts_query(self.at) {
            self.clause(id, Clause::InsertColumns);
            self.target_columns(id);
        }
        while self.is_any(&["overriding", "system", "user", "default", "value"]) {
            self.at += 1;
        }
        if self.starts_query(self.at) && !self.is("values") {
            self.statement(Some(id), self.position(), false);
        }
        self.clauses(id);
    }

    /// `(a, b)` with columns of the table that is changed.
    fn target_columns(&mut self, id: ScopeId) {
        for name in self.name_list() {
            self.refer(ReferenceKind::TargetColumn, &[name], id);
        }
    }

    /// The clauses of a query or change, in any order.
    fn clauses(&mut self, id: ScopeId) {
        while !self.done() && !self.is(")") && !self.is(";") {
            let before = self.at;
            if self.is_any(&["union", "intersect", "except"]) {
                return;
            }
            let kind = self.analysis.scope(id).kind;
            if self.is("select") {
                // A second statement whose semicolon is missing.
                if !self.analysis.scope(id).clauses.is_empty() {
                    return;
                }
                self.clause(id, Clause::Select);
                self.at += 1;
                self.eat("all");
                if self.eat("distinct") && self.eat("on") && self.eat("(") {
                    self.expressions(id, false);
                    self.eat(")");
                }
                self.modifiers();
                self.select_list(id);
            } else if self.is_any(&["from", "using"]) {
                self.clause(id, Clause::From);
                self.at += 1;
                self.from(id);
            } else if self.is("where") {
                self.condition(id, Clause::Where);
            } else if self.is("group") {
                self.condition(id, Clause::GroupBy);
            } else if self.is("having") {
                self.condition(id, Clause::Having);
            } else if self.is("order") {
                self.condition(id, Clause::OrderBy);
            } else if self.is_any(&["limit", "offset", "fetch"]) {
                self.condition(id, Clause::Limit);
            } else if self.is("for")
                && self.is_any_at(self.at + 1, &["update", "share", "no", "key"])
            {
                self.locking(id);
            } else if self.is("window") {
                self.clause(id, Clause::Window);
                self.at += 1;
                while let Some(_name) = self.name() {
                    self.eat("as");
                    if self.eat("(") {
                        self.expressions(id, false);
                        self.eat(")");
                    }
                    if !self.eat(",") {
                        break;
                    }
                }
            } else if self.is("on") && self.next_is("conflict") {
                self.clause(id, Clause::OnConflict);
                self.at += 2;
                if self.is("(") {
                    self.at += 1;
                    self.expressions(id, false);
                    self.eat(")");
                }
                let at = self.before();
                let name = Name {
                    text: "excluded".into(),
                    quoted: false,
                    range: at..at,
                };
                self.add_new_row(id, name);
            } else if self.mysql && self.is("on") && self.next_is("duplicate") {
                self.clause(id, Clause::OnConflict);
                self.at += 2;
                self.eat("key");
                if self.is("update") {
                    self.clause(id, Clause::Set);
                    self.at += 1;
                    self.assignments(id);
                }
            } else if self.mysql && kind == ScopeKind::Insert && self.is("as") {
                // `values (…) as new`
                self.at += 1;
                if let Some(name) = self.name() {
                    self.add_new_row(id, name);
                    self.name_list();
                }
            } else if self.is("on") {
                self.condition(id, Clause::On);
            } else if self.is("set") && kind != ScopeKind::Select {
                self.clause(id, Clause::Set);
                self.at += 1;
                self.assignments(id);
            } else if self.is("values") {
                self.clause(id, Clause::Values);
                self.at += 1;
                self.expressions(id, false);
            } else if self.is("returning") {
                self.clause(id, Clause::Returning);
                self.at += 1;
                self.select_list(id);
            } else if kind == ScopeKind::Merge && self.is("insert") {
                self.clause(id, Clause::InsertColumns);
                self.at += 1;
                self.target_columns(id);
            } else if matches!(kind, ScopeKind::Merge | ScopeKind::Insert)
                && self.is_any(&[
                    "when", "matched", "not", "then", "do", "update", "delete", "nothing", "and",
                ])
            {
                match self.is("and") {
                    true => self.condition(id, Clause::On),
                    false => self.at += 1,
                }
            } else if self.is("into") || self.is("for") || (self.mysql && self.is("lock")) {
                self.clause(id, Clause::Other);
                self.at += 1;
                self.path();
            } else if self.starts_statement(before) {
                return;
            } else {
                self.expressions(id, false);
            }
            if self.at == before {
                self.at += 1;
            }
        }
    }

    /// Something that can only be the next statement.
    fn starts_statement(&self, at: usize) -> bool {
        self.starts_query(at) && !self.is_at(at, "(") && !self.is_at(at, "values")
    }

    /// Names the row that couldn't be inserted.
    fn add_new_row(&mut self, id: ScopeId, name: Name) {
        let at = self.before();
        let scope = self.scope(id);
        if let Some(Source {
            kind: SourceKind::Table(path),
            ..
        }) = scope.sources.first()
        {
            let source = Source {
                kind: SourceKind::Table(path.clone()),
                alias: Some(name),
                columns: Vec::new(),
                range: at..at,
            };
            scope.sources.push(source);
        }
    }

    fn condition(&mut self, id: ScopeId, clause: Clause) {
        self.clause(id, clause);
        self.at += 1;
        if matches!(clause, Clause::GroupBy | Clause::OrderBy) {
            self.eat("by");
        }
        self.expressions(id, false);
    }

    /// `a = 1, (b, c) = (…)`
    fn assignments(&mut self, id: ScopeId) {
        loop {
            if self.is("(") {
                self.target_columns(id);
            } else {
                let path = self.path();
                // Elsewhere, what stands behind a column is a part of it.
                let kind = match self.mysql && path.len() > 1 {
                    true => ReferenceKind::Column,
                    false => ReferenceKind::TargetColumn,
                };
                if !path.is_empty() {
                    self.refer(kind, &path, id);
                }
            }
            self.expression(id);
            if !self.eat(",") {
                break;
            }
        }
    }

    fn output_star(&mut self, id: ScopeId) {
        let at = self.before();
        self.scope(id).output.push(OutputColumn {
            name: None,
            value: OutputValue::Star(Vec::new()),
            range: at..at,
        });
    }

    fn select_list(&mut self, id: ScopeId) {
        loop {
            let start = self.position();
            let first = self.at;
            if self.is("*") {
                self.at += 1;
                self.push_output(id, start, None, OutputValue::Star(Vec::new()));
            } else {
                let references = self.analysis.references.len();
                self.expression(id);
                let end = self.at;
                let alias = match self.eat("as") {
                    // Behind `as` any word is a name.
                    true if self.kind(self.at) == Some(TokenKind::Word) && !self.is("from") => {
                        let range = self.tokens[self.at].range.clone();
                        self.at += 1;
                        Some(Name {
                            text: self.dialect.fold(&self.sql[range.clone()]),
                            quoted: false,
                            range,
                        })
                    }
                    // Not the rest of a type, as in `time '10:00'`.
                    _ if self.ends_output(self.at + 1) => self.name(),
                    _ => None,
                };
                if end > first {
                    let (name, value) = self.output(first, end, references);
                    self.push_output(id, start, alias.or(name), value);
                }
            }
            if !self.eat(",") {
                break;
            }
        }
    }

    /// Whether what stands here can follow a column of a select list.
    fn ends_output(&self, at: usize) -> bool {
        let words = [
            "from",
            "into",
            "where",
            "group",
            "having",
            "window",
            "order",
            "limit",
            "offset",
            "fetch",
            "for",
            "union",
            "intersect",
            "except",
            "on",
            "select",
        ];
        matches!(self.kind(at), None | Some(TokenKind::Semicolon))
            || self.is_at(at, ",")
            || self.is_at(at, ")")
            || self.is_any_at(at, &words)
    }

    fn push_output(&mut self, id: ScopeId, start: usize, name: Option<Name>, value: OutputValue) {
        let range = start..self.before();
        self.scope(id)
            .output
            .push(OutputColumn { name, value, range });
    }

    /// What the expression between two tokens gives back. `references` is how
    /// many there were before it.
    fn output(&self, first: usize, end: usize, references: usize) -> (Option<Name>, OutputValue) {
        let new = self.analysis.references.get(references);
        let span = self.tokens[first].range.start..self.tokens[end - 1].range.end;
        if let Some(name) = new {
            if name.kind == ReferenceKind::Column && name.range == span {
                return (
                    name.path.last().cloned(),
                    OutputValue::Column(name.path.clone()),
                );
            }
            // `t.*`
            if name.kind == ReferenceKind::Column
                && name.range.start == span.start
                && self.is_at(end - 1, "*")
                && self.is_at(end - 2, ".")
                && end - first == name.path.len() * 2 + 1
            {
                return (None, OutputValue::Star(name.path.clone()));
            }
        }
        if self.mysql {
            // The column is called just like the expression.
            let name = Name {
                text: self.sql[span.clone()].to_owned(),
                quoted: true,
                range: span,
            };
            return (Some(name), OutputValue::Expression(None));
        }
        // Postgres calls the column after the function or the column inside
        // a cast.
        let cast = (first..end).rev().find(|at| self.is_at(*at, ":"));
        let type_name = cast.map(|at| {
            let range = self.tokens[at].range.end..span.end;
            self.sql[range].trim().to_owned()
        });
        let type_name = type_name.filter(|name| {
            !name.contains(['=', '+', '-', '*', '/', '|', '<', '>', '\'']) && !name.is_empty()
        });
        let name = new
            .filter(|name| name.range.start == span.start)
            .and_then(|name| match name.kind {
                ReferenceKind::Function if self.is_at(end - 1, ")") => name.path.last(),
                ReferenceKind::Column if type_name.is_some() => name.path.last(),
                _ => None,
            });
        (name.cloned(), OutputValue::Expression(type_name))
    }

    /// The tables of `from`, with their joins.
    fn from(&mut self, id: ScopeId) {
        loop {
            self.table(id);
            loop {
                if self.is_any(&[
                    "natural", "inner", "cross", "left", "right", "full", "outer",
                ]) {
                    self.at += 1;
                } else if self.is("join") || (self.mysql && self.is("straight_join")) {
                    self.at += 1;
                    self.table(id);
                } else if self.is("on") && !self.next_is("conflict") {
                    self.condition(id, Clause::On);
                    self.resume_from(id);
                } else if self.is("using") && self.next_is("(") {
                    self.clause(id, Clause::Using);
                    self.at += 1;
                    for name in self.name_list() {
                        self.refer(ReferenceKind::Column, &[name], id);
                    }
                    if self.eat("as") {
                        self.name();
                    }
                    self.resume_from(id);
                } else {
                    break;
                }
            }
            if !self.eat(",") {
                break;
            }
        }
    }

    /// After the condition of a join, the list of tables goes on.
    fn resume_from(&mut self, id: ScopeId) {
        if self.is(",")
            || (self.mysql && self.is("straight_join"))
            || self.is_any(&["join", "left", "right", "inner", "full", "cross", "natural"])
        {
            self.clause(id, Clause::From);
        }
    }

    /// One table, function, or subquery with its alias.
    fn table(&mut self, id: ScopeId) {
        let start = self.position();
        self.eat("only");
        let lateral = self.eat("lateral");
        let kind = if self.is("(") {
            if self.starts_query(self.at) && self.depth < MAX_DEPTH {
                self.at += 1;
                let query = self.statement(Some(id), self.before(), lateral);
                self.close_parenthesis();
                SourceKind::Subquery(query)
            } else {
                // `(a join b on …)`
                self.at += 1;
                self.depth += 1;
                if self.depth < MAX_DEPTH {
                    self.from(id);
                }
                self.depth -= 1;
                self.close_parenthesis();
                return;
            }
        } else {
            let path = self.path();
            if path.is_empty() {
                return;
            }
            let is_insert = self.analysis.scope(id).kind == ScopeKind::Insert;
            if self.is("(") && !is_insert {
                self.refer(ReferenceKind::Function, &path, id);
                self.at += 1;
                self.expressions(id, false);
                self.close_parenthesis();
                if self.is("with") && self.next_is("ordinality") {
                    self.at += 2;
                }
                SourceKind::Function(path)
            } else {
                self.refer(ReferenceKind::Table, &path, id);
                self.eat("*");
                SourceKind::Table(path)
            }
        };
        if self.mysql && self.is("partition") && self.next_is("(") {
            self.at += 2;
            self.close_parenthesis();
        }
        let explicit = self.eat("as");
        let alias = match self.is_alias(explicit) {
            true => self.name(),
            false => None,
        };
        let is_insert = self.analysis.scope(id).kind == ScopeKind::Insert;
        let columns = match alias.is_some() && !is_insert {
            true => self.column_definitions(),
            false => Vec::new(),
        };
        let range = start..self.before();
        self.scope(id).sources.push(Source {
            kind,
            alias,
            columns,
            range,
        });
        // `use index for join (a, b)`
        while self.mysql
            && self.is_any(&["use", "force", "ignore"])
            && self.is_any_at(self.at + 1, &["index", "key"])
        {
            while !self.done() && !self.is("(") {
                self.at += 1;
            }
            self.eat("(");
            self.close_parenthesis();
            self.eat(",");
        }
        if self.sqlite && self.is("indexed") && self.next_is("by") {
            self.at += 2;
            self.name();
        } else if self.sqlite && self.is("not") && self.next_is("indexed") {
            self.at += 2;
        }
        if self.is("tablesample") {
            self.at += 1;
            self.path();
            if self.eat("(") {
                self.close_parenthesis();
            }
        }
    }

    /// Whether the next word renames the table before it.
    fn is_alias(&self, explicit: bool) -> bool {
        if explicit {
            return self.is_name(self.at);
        }
        let clause = self.is("set")
            || (self.is("values") && self.next_is("("))
            || (self.is("default") && self.next_is("values"))
            || self.is("overriding")
            || (self.sqlite && self.is("indexed") && self.next_is("by"));
        self.is_name(self.at) && !clause
    }

    /// Expressions with commas between them.
    fn expressions(&mut self, id: ScopeId, cast: bool) {
        loop {
            self.any_expression(id, cast);
            if !self.eat(",") {
                break;
            }
        }
    }

    fn expression(&mut self, id: ScopeId) {
        self.any_expression(id, false);
    }

    /// Reads on until something that can't be part of an expression. Inside of
    /// `cast(…)`, a type follows `as`.
    fn any_expression(&mut self, id: ScopeId, cast: bool) {
        // Whether a value just ended, so that a name now would be an alias.
        let mut value = false;
        while !self.done() {
            let at = self.at;
            match self.kind(at) {
                Some(TokenKind::Semicolon) | None => return,
                Some(TokenKind::Symbol) => match self.text(at) {
                    "," | ")" => return,
                    "(" => {
                        self.parenthesis(id);
                        value = true;
                    }
                    "[" => {
                        self.at += 1;
                        value = false;
                    }
                    "]" => {
                        self.at += 1;
                        value = true;
                    }
                    ":" if self.is_at(at + 1, ":") => {
                        self.at += 2;
                        self.type_name(id);
                        value = true;
                    }
                    // `:name`
                    ":" if self.kind(at + 1) == Some(TokenKind::Word)
                        && self.touches(at)
                        && !value =>
                    {
                        self.at += 2;
                        value = true;
                    }
                    // `${name}`
                    "$" if self.is_at(at + 1, "{") => {
                        self.at += 2;
                        while !self.done() && !self.eat("}") {
                            self.at += 1;
                        }
                        value = true;
                    }
                    // `@name` and `@@session.name`
                    "@" if self.mysql => {
                        while self.is("@") {
                            self.at += 1;
                        }
                        self.skip_name();
                        while self.eat(".") {
                            self.skip_name();
                        }
                        value = true;
                    }
                    "*" if !value => {
                        self.at += 1;
                        value = true;
                    }
                    _ => {
                        self.at += 1;
                        value = false;
                    }
                },
                Some(TokenKind::Word) => {
                    if self.is_clause() {
                        return;
                    }
                    if self.is("as") {
                        if !cast {
                            return;
                        }
                        self.at += 1;
                        self.type_name(id);
                        continue;
                    }
                    if self.syntax_word() {
                        value = matches!(self.text(self.at - 1), "null" | "true" | "false" | "end")
                            || self.is_at(self.at - 1, "end")
                            || self.is_at(self.at - 1, "null");
                        continue;
                    }
                    if value {
                        return;
                    }
                    // `_utf8mb4 'text'`
                    if self.mysql
                        && self.text(at).starts_with('_')
                        && self.kind(at + 1) == Some(TokenKind::String)
                    {
                        self.at += 1;
                        continue;
                    }
                    // MariaDB's `next value for numbers`
                    if self.mysql
                        && self.is_any(&["next", "previous"])
                        && self.is_at(at + 1, "value")
                        && self.is_at(at + 2, "for")
                    {
                        self.at += 3;
                        continue;
                    }
                    self.operand(id);
                    value = true;
                }
                Some(TokenKind::QuotedIdentifier) => {
                    if value {
                        return;
                    }
                    self.operand(id);
                    value = true;
                }
                Some(_) => {
                    self.at += 1;
                    value = true;
                }
            }
        }
    }

    /// Whether a token and the next one have nothing between them.
    fn touches(&self, at: usize) -> bool {
        match (self.tokens.get(at), self.tokens.get(at + 1)) {
            (Some(one), Some(next)) => one.range.end == next.range.start,
            _ => false,
        }
    }

    /// Whether the next word ends an expression.
    fn is_clause(&self) -> bool {
        if self.is_at(self.at + 1, ".") {
            return false;
        }
        if self.is_any(&["left", "right"]) {
            return !self.next_is("(");
        }
        if self.is("from") {
            // `a is distinct from b`, and `extract(year from a)` in
            // parentheses, where there is no clause to end.
            return !self.is_at(self.at.wrapping_sub(1), "distinct");
        }
        if self.is("group") {
            return !self.is_at(self.at.wrapping_sub(1), "within");
        }
        if self.mysql && self.is_any(&["values", "for"]) && self.is_inside_value() {
            return false;
        }
        self.is_any(CLAUSES)
            || (self.mysql && self.is("straight_join"))
            || (self.mysql && self.is("lock") && self.next_is("in"))
            || (self.mysql && self.is("set"))
            || (self.is("when") && self.is_any_at(self.at + 1, &["matched"]))
            || (self.is("when") && self.next_is("not") && self.is_at(self.at + 2, "matched"))
            || (self.is("set") && self.is_name(self.at + 1))
            || (self.is("values") && self.next_is("("))
            || (self.is("then")
                && self.is_any_at(self.at + 1, &["update", "delete", "insert", "do"]))
            || self.starts_statement(self.at)
    }

    /// Whether something is still missing before the next token, as in
    /// `a = values(b)`.
    fn is_inside_value(&self) -> bool {
        let before = self.at.wrapping_sub(1);
        self.kind(before) == Some(TokenKind::Symbol) && self.text(before) != ")"
    }

    fn is_any_at(&self, at: usize, words: &[&str]) -> bool {
        words.iter().any(|word| self.is_at(at, word))
    }

    /// Skips a word that belongs to the syntax of an expression.
    fn syntax_word(&mut self) -> bool {
        let at = self.at;
        let after = |word: &str| at > 0 && self.is_at(at - 1, word);
        let before = |word: &str| self.is_at(at + 1, word);
        if before(".") {
            return false;
        }
        let word = self.text(at).to_ascii_lowercase();
        let syntax = match word.as_str() {
            "between" | "escape" => !after(",") && at > 0,
            "over" | "filter" => after(")"),
            "within" => before("group"),
            "group" => after("within"),
            "partition" => before("by"),
            "by" => after("partition") || after("group") || after("order"),
            "rows" | "range" | "groups" => {
                before("between") || before("unbounded") || before("current")
            }
            "unbounded" => before("preceding") || before("following"),
            "preceding" | "following" => true,
            "current" => before("row"),
            "row" => after("current") || before("("),
            "nulls" => before("first") || before("last"),
            "first" | "last" => after("nulls"),
            "exists" => before("("),
            "at" => before("time"),
            "time" => after("at"),
            "zone" => after("time"),
            "interval" | "date" | "timestamp" | "timestamptz" => {
                self.kind(at + 1) == Some(TokenKind::String)
            }
            "skip" | "locked" | "nowait" => true,
            // Functions, although they are reserved.
            "left" | "right" => !before("("),
            // A function, although it is reserved.
            "values" if self.mysql => true,
            // Between two values, where nothing else could be.
            "glob" | "match" | "regexp" | "isnull" | "notnull" if self.sqlite => {
                let starts = [
                    "select", "where", "and", "or", "on", "by", "when", "then", "else",
                ];
                at > 0
                    && !(self.is_any_at(at - 1, &starts)
                        || self.kind(at - 1) == Some(TokenKind::Symbol)
                            && !matches!(self.text(at - 1), ")" | "]"))
            }
            "exclude" if self.sqlite => {
                let what = ["no", "current", "group", "ties"];
                self.is_any_at(at + 1, &what)
            }
            "ties" | "no" | "others" if self.sqlite => after("exclude") || after("no"),
            _ if (self.mysql || self.sqlite) && after("collate") => true,
            _ if self.mysql && UNITS.contains(&word.as_str()) => {
                !before("(") && (1..=8).any(|back| at >= back && self.is_at(at - back, "interval"))
            }
            _ if self.mysql && FOLLOWERS.iter().any(|(follower, _)| *follower == word) => {
                let mut followers = FOLLOWERS.iter();
                followers.any(|(own, words)| *own == word && words.iter().any(|word| after(word)))
                    || self.is_reserved(at)
            }
            _ => self.is_reserved(at),
        };
        self.at += usize::from(syntax);
        syntax
    }

    /// A column, a function with its arguments, or `t.*`.
    fn operand(&mut self, id: ScopeId) {
        let function = |parser: &Self| parser.is("(");
        if self.is_any(&["left", "right"]) {
            self.at += 1;
            return;
        }
        let path = self.path();
        if path.is_empty() {
            self.at += 1;
            return;
        }
        if !function(self) {
            self.refer(ReferenceKind::Column, &path, id);
            // `t.*`
            if self.is_at(self.at.wrapping_sub(1), ".") {
                self.eat("*");
            }
            return;
        }
        self.refer(ReferenceKind::Function, &path, id);
        let cast = matches!(path.as_slice(), [name] if name.text.eq_ignore_ascii_case("cast"));
        self.arguments(id, cast);
    }

    fn parenthesis(&mut self, id: ScopeId) {
        let cast = self.is_at(self.at.wrapping_sub(1), "cast");
        if self.starts_query(self.at + 1) && self.depth < MAX_DEPTH {
            self.at += 1;
            self.statement(Some(id), self.before(), true);
            self.close_parenthesis();
        } else {
            self.arguments(id, cast);
        }
    }

    /// Everything up to the closing parenthesis. Words like `from` and
    /// `order by` are part of it, as in `extract(year from a)`.
    fn arguments(&mut self, id: ScopeId, cast: bool) {
        self.at += 1;
        if self.starts_query(self.at) && self.depth < MAX_DEPTH {
            self.statement(Some(id), self.before(), true);
            self.close_parenthesis();
            return;
        }
        self.depth += 1;
        while !self.done() && !self.is(")") && self.depth < MAX_DEPTH {
            let before = self.at;
            // A clause can only be in here if a parenthesis is missing.
            let unclosed = self.is("from") && self.is_name(self.at + 1) && !self.closes_soon()
                || (self.is("where") && !self.is_at(self.at.wrapping_sub(2), "filter"));
            if unclosed {
                self.depth -= 1;
                return;
            }
            self.expressions(id, cast);
            if self.at == before {
                self.at += 1;
            }
        }
        self.depth -= 1;
        self.eat(")");
    }

    /// Whether the parenthesis around the current token is closed at all.
    fn closes_soon(&self) -> bool {
        let mut depth = 0;
        for at in self.at..self.tokens.len() {
            match self.text(at) {
                "(" => depth += 1,
                ")" if depth == 0 => return true,
                ")" => depth -= 1,
                _ => {}
            }
        }
        false
    }

    fn type_name(&mut self, id: ScopeId) {
        let path = self.path();
        if path.is_empty() {
            return;
        }
        self.refer(ReferenceKind::Type, &path, id);
        while self.is_any(&["varying", "precision"]) {
            self.at += 1;
        }
        if self.is("(") && self.kind(self.at + 1) == Some(TokenKind::Number) {
            self.at += 1;
            self.close_parenthesis();
        }
        if self.is_any(&["with", "without"]) && self.next_is("time") {
            self.at += 3.min(self.tokens.len() - self.at);
        }
        while self.is("[") {
            while !self.done() && !self.eat("]") {
                self.at += 1;
            }
        }
    }

    /// Definitions and the rest: finds the tables they are about, and the
    /// query of a view.
    fn other(&mut self, id: ScopeId) {
        self.clause(id, Clause::Other);
        let first = self.at;
        let creates = self.is("create");
        while !self.done() {
            let at = self.at;
            if self.is(")") && self.analysis.scope(id).parent.is_some() {
                return;
            }
            // `begin select 1; select 2; end`
            let in_body = (self.mysql || self.sqlite)
                && creates
                && at > first
                && self.is_any_at(at - 1, &[";", "begin", "then", "else", "loop", "do"]);
            if self.starts_query(at)
                && at > first
                && (self.is_at(at - 1, "as")
                    || self.is_at(at - 1, "(")
                    || self.is_at(at - 1, "for")
                    || in_body
                    || !creates)
                // `grant select on t`, `create trigger … after update on t`
                && (in_body || !self.is_any(&["update", "delete", "insert", "table"]))
                && !self.is_at(first, "grant")
                && !self.is_at(first, "revoke")
            {
                self.statement(Some(id), self.position(), false);
                continue;
            }
            let shown = &["columns", "fields", "index", "indexes", "keys"];
            let names_table = match () {
                () if self.mysql && at == first && self.is_any(&["describe", "desc"]) => true,
                () if self.mysql && self.is_at(first, "show") && self.is_any(&["from", "in"]) => {
                    self.is_any_at(at - 1, shown)
                }
                () if self.mysql && self.is_at(first, "lock") => self.is("tables"),
                () if self.is("table") || self.is("view") => true,
                () if self.is("truncate") || self.is("copy") || self.is("lock") => {
                    at == first && !self.next_is("table")
                }
                () if self.is("analyze") || self.is("vacuum") => {
                    at == first && !self.next_is("analyze")
                }
                () if self.is("on") => {
                    (creates || self.is_at(first, "grant") || self.is_at(first, "revoke"))
                        && !self
                            .is_any_at(at + 1, &["delete", "update", "schema", "function", "all"])
                }
                () => self.is("references"),
            };
            self.at += 1;
            if !names_table {
                if self.is(":") && self.next_is(":") {
                    self.at += 2;
                    self.type_name(id);
                }
                continue;
            }
            while self.is_any(&["if", "not", "exists", "only", "concurrently"]) {
                self.at += 1;
            }
            let is_new = creates && (self.is_at(at, "table") || self.is_at(at, "view"));
            let start = self.position();
            let path = self.path();
            if path.is_empty() || is_new {
                continue;
            }
            self.refer(ReferenceKind::Table, &path, id);
            let range = start..self.before();
            self.scope(id).sources.push(Source {
                kind: SourceKind::Table(path),
                alias: None,
                columns: Vec::new(),
                range,
            });
            if self.is_at(at, "references") && self.is("(") {
                // Columns of another table than the statement is about.
                self.name_list();
            } else if self.is("(") {
                self.at += 1;
                self.expressions(id, false);
                self.eat(")");
            }
        }
    }
}

/// The name inside a quoted identifier, which may lack its end.
pub(crate) fn unquote(text: &str) -> String {
    let start = text.find(['"', '`', '[']).unwrap_or(0);
    let Some(quote) = text[start..].chars().next() else {
        return String::new();
    };
    let close = if quote == '[' { ']' } else { quote };
    let inner = &text[start + quote.len_utf8()..];
    let inner = match inner.strip_suffix(close) {
        // In an unfinished `"a""`, the last quote belongs to the name.
        Some(rest) if (inner.len() - inner.trim_end_matches(close).len()) % 2 == 1 => rest,
        _ => inner,
    };
    inner.replace(&format!("{close}{close}"), &close.to_string())
}
