//! The SQL of MySQL and MariaDB. What only one of them has is read for both:
//! a mistake that is missed is better than a wrong alarm.

use super::*;

/// The units of an interval.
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
    "second_microsecond",
    "minute_microsecond",
    "minute_second",
    "hour_microsecond",
    "hour_second",
    "hour_minute",
    "day_microsecond",
    "day_second",
    "day_minute",
    "day_hour",
    "year_month",
    "sql_tsi_microsecond",
    "sql_tsi_second",
    "sql_tsi_minute",
    "sql_tsi_hour",
    "sql_tsi_day",
    "sql_tsi_week",
    "sql_tsi_month",
    "sql_tsi_quarter",
    "sql_tsi_year",
];

impl Parser<'_> {
    /// Several symbols without a gap, such as `<=>`. Returns where they end.
    fn symbols(&self, at: usize, wanted: &str) -> Option<usize> {
        for (ix, char) in wanted.char_indices() {
            let is_same = self.kind(at + ix) == Some(TokenKind::Symbol)
                && self.text(at + ix).starts_with(char)
                && self.text(at + ix).len() == 1;
            if !is_same || (ix > 0 && !self.touches(at + ix)) {
                return None;
            }
        }
        Some(at + wanted.len())
    }

    fn eat_symbols(&mut self, wanted: &str) -> bool {
        let end = self.symbols(self.at, wanted);
        self.at = end.unwrap_or(self.at);
        end.is_some()
    }

    pub(super) fn my_top(&mut self) -> Parsed<Statement> {
        // The server runs what is in some comments.
        if self.tokens.iter().any(|token| {
            token.kind == TokenKind::Symbol && self.sql[token.range.clone()].starts_with("/*")
        }) {
            return self.stop();
        }
        if self.eat_any(&["explain", "describe", "desc", "analyze"]) {
            loop {
                if self.eat("format") {
                    self.expect("=")?;
                    self.at += 1;
                } else if self.eat("into") {
                    self.my_variable()?;
                } else if !self.eat_any(&["analyze", "extended", "partitions"]) {
                    return self.my_statement();
                }
            }
        }
        if self.is("create") {
            return self.my_create();
        }
        self.my_statement()
    }

    fn my_create(&mut self) -> Parsed<Statement> {
        self.expect("create")?;
        self.eat_all(&["or", "replace"]);
        if self.eat_all(&["algorithm", "="]) {
            self.at += 1;
        }
        if self.eat_all(&["definer", "="]) {
            self.at += 1;
            if self.eat("@") {
                self.at += 1;
            }
            self.eat_all(&["(", ")"]);
        }
        if self.eat_all(&["sql", "security"]) {
            self.at += 1;
        }
        let is_table = !self.is("view");
        if is_table {
            self.eat("temporary");
            self.expect("table")?;
        } else {
            self.expect("view")?;
        }
        self.eat_all(&["if", "not", "exists"]);
        self.path()?;
        if !is_table && self.is("(") {
            self.names()?;
        }
        if !is_table {
            self.expect("as")?;
        } else {
            self.eat("as");
        }
        if !self.starts_query(self.at) {
            return self.stop();
        }
        let query = self.my_query()?;
        if !is_table && self.eat("with") {
            self.eat_any(&["cascaded", "local"]);
            self.expect_all(&["check", "option"])?;
        }
        Ok(Statement::Query(query))
    }

    fn my_statement(&mut self) -> Parsed<Statement> {
        if self.is_any(&["insert", "replace"]) {
            return Ok(Statement::Insert(Box::new(self.my_insert()?)));
        }
        let with = self.my_with()?;
        if self.is("update") {
            return Ok(Statement::Modify(Box::new(self.my_update(with)?)));
        }
        if self.is("delete") {
            return Ok(Statement::Modify(Box::new(self.my_delete(with)?)));
        }
        Ok(Statement::Query(self.my_query_after(with)?))
    }

    // --- Queries ---

    fn my_with(&mut self) -> Parsed<With> {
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
            this.expect_all(&["as", "("])?;
            let body = this.nested(Self::my_query)?;
            this.expect(")")?;
            // `cycle a restrict` is only in MariaDB.
            if this.eat("cycle") {
                this.list(Self::name)?;
                this.expect("restrict")?;
            }
            Ok(Cte {
                range: name.range.start..this.end(),
                name,
                columns,
                body: Statement::Query(body),
            })
        })?;
        Ok(with)
    }

    fn my_query(&mut self) -> Parsed<Query> {
        let with = self.my_with()?;
        self.my_query_after(with)
    }

    fn my_query_after(&mut self, with: With) -> Parsed<Query> {
        let start = self.start();
        let plain = |body, range| Query {
            with: With::default(),
            body,
            order: Vec::new(),
            limit: Vec::new(),
            one_row: false,
            range,
        };
        let mut body = self.my_term()?;
        let mut parts = 0;
        while self.eat_any(&["union", "intersect", "except"]) {
            if !self.eat("all") {
                self.eat("distinct");
            }
            parts += 1;
            if parts > MAX_CHAIN {
                return self.stop();
            }
            let left = plain(body, start..self.end());
            let from = self.start();
            let right = self.my_term()?;
            let right = plain(right, from..self.end());
            body = Body::Set(Box::new(left), Box::new(right));
        }
        let mut query = Query {
            with,
            ..plain(body, start..start)
        };
        if self.eat_all(&["order", "by"]) {
            query.order = self.my_order()?;
        }
        self.my_limit(&mut query)?;
        loop {
            if self.eat("for") {
                if !self.eat_any(&["update", "share"]) {
                    return self.stop();
                }
                if self.eat("of") {
                    self.list(Self::path)?;
                }
                if self.eat("wait") {
                    self.at += 1;
                } else if !self.eat("nowait") {
                    self.eat_all(&["skip", "locked"]);
                }
            } else if !self.eat_all(&["lock", "in", "share", "mode"]) && !self.my_into()? {
                break;
            }
        }
        query.range = start..self.end();
        Ok(query)
    }

    fn my_limit(&mut self, query: &mut Query) -> Parsed<()> {
        if self.eat("limit") {
            let first = self.my_bits()?;
            query.one_row = matches!(first.kind, ExprKind::Number(1));
            query.limit.push(first);
            if self.eat(",") {
                let count = self.my_bits()?;
                query.one_row = matches!(count.kind, ExprKind::Number(1));
                query.limit.push(count);
            } else if self.eat("offset") {
                query.limit.push(self.my_bits()?);
            }
            if self.eat_all(&["rows", "examined"]) {
                query.limit.push(self.my_bits()?);
            }
            return Ok(());
        }
        if self.eat("offset") {
            query.limit.push(self.my_bits()?);
            if !self.eat_any(&["row", "rows"]) {
                return self.stop();
            }
        }
        if self.eat("fetch") {
            if !self.eat_any(&["first", "next"]) {
                return self.stop();
            }
            if !self.is_any(&["row", "rows"]) {
                query.limit.push(self.my_bits()?);
            }
            let known = self.eat_any(&["row", "rows"])
                && (self.eat("only") || self.eat_all(&["with", "ties"]));
            if !known {
                return self.stop();
            }
        }
        Ok(())
    }

    /// `into @a, b`, `into outfile '…'`
    fn my_into(&mut self) -> Parsed<bool> {
        if !self.eat("into") {
            return Ok(false);
        }
        if self.is_any(&["outfile", "dumpfile"])
            && self.kind(self.at + 1) == Some(TokenKind::String)
        {
            self.at += 2;
            // How the file is written
            while self.is_any(&[
                "character",
                "set",
                "charset",
                "fields",
                "columns",
                "lines",
                "terminated",
                "optionally",
                "enclosed",
                "escaped",
                "starting",
                "by",
            ]) {
                let is_set = self.is_any(&["set", "charset"]);
                self.at += 1;
                if is_set || self.kind(self.at) == Some(TokenKind::String) {
                    self.at += 1;
                }
            }
            return Ok(true);
        }
        self.list(|this| match this.is("@") {
            true => this.my_variable(),
            false => this.name().map(drop),
        })?;
        Ok(true)
    }

    /// `@a`, `@'a b'`, `@@global.a`
    fn my_variable(&mut self) -> Parsed<()> {
        self.expect("@")?;
        let is_system = self.is("@") && self.touches(self.at);
        self.at += usize::from(is_system);
        let is_name = matches!(
            self.kind(self.at),
            Some(
                TokenKind::Word
                    | TokenKind::QuotedIdentifier
                    | TokenKind::String
                    | TokenKind::Number
            )
        );
        if !is_name || !self.touches(self.at) {
            return self.stop();
        }
        self.at += 1;
        while self.is(".") && self.touches(self.at) {
            self.at += 2;
        }
        Ok(())
    }

    fn my_term(&mut self) -> Parsed<Body> {
        if self.eat("(") {
            let inner = self.nested(Self::my_query)?;
            self.expect(")")?;
            return Ok(Body::Nested(Box::new(inner)));
        }
        if self.eat("values") {
            return Ok(Body::Values(self.my_rows()?));
        }
        if self.eat("table") {
            return Ok(Body::Table(self.path()?));
        }
        self.expect("select")?;
        Ok(Body::Select(Box::new(self.my_select()?)))
    }

    /// `(1, 2), row(3, default), ()`
    fn my_rows(&mut self) -> Parsed<Vec<Vec<Expr>>> {
        self.list(|this| {
            this.eat("row");
            this.expect("(")?;
            if this.eat(")") {
                return Ok(Vec::new());
            }
            let row = this.list(Self::my_value)?;
            this.expect(")")?;
            Ok(row)
        })
    }

    /// An expression, or `default`.
    fn my_value(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.is("default") && !self.is_at(self.at + 1, "(") {
            self.at += 1;
            return Ok(self.made(start, ExprKind::Constant));
        }
        self.my_expr()
    }

    fn my_select(&mut self) -> Parsed<Select> {
        const OPTIONS: &[&str] = &[
            "all",
            "distinct",
            "distinctrow",
            "high_priority",
            "straight_join",
            "sql_small_result",
            "sql_big_result",
            "sql_buffer_result",
            "sql_cache",
            "sql_no_cache",
            "sql_calc_found_rows",
        ];
        let mut select = Select::default();
        // Some of them can also be the name of a column.
        while self.is_any(OPTIONS)
            && (self.is_at(self.at + 1, "*")
                || self.is_at(self.at + 1, "(")
                || self.is_at(self.at + 1, "@")
                || matches!(
                    self.kind(self.at + 1),
                    Some(
                        TokenKind::Word
                            | TokenKind::QuotedIdentifier
                            | TokenKind::String
                            | TokenKind::Number
                            | TokenKind::Parameter
                    )
                ))
            && !self.is_at(self.at + 1, "as")
            && !self.is_at(self.at + 1, "from")
        {
            self.at += 1;
        }
        select.output = self.my_outputs()?;
        self.my_into()?;
        if self.eat("from") && !self.eat("dual") {
            select.from = self.list(Self::my_from)?;
        }
        if self.eat("where") {
            select.condition = Some(self.my_expr()?);
        }
        select.condition_end = self.end();
        if self.eat_all(&["group", "by"]) {
            let is_rollup = self.eat_all(&["rollup", "("]);
            select.group = self.my_order()?;
            if is_rollup {
                self.expect(")")?;
            }
            select.grouping_sets = is_rollup || self.eat_all(&["with", "rollup"]);
            select.group_end = Some(self.end());
        }
        if self.eat("having") {
            select.having = Some(self.my_expr()?);
        }
        if self.eat("window") {
            let windows = self.list(|this| {
                this.name()?;
                this.expect("as")?;
                this.my_window()
            })?;
            select.windows = windows.into_iter().flatten().collect();
        }
        Ok(select)
    }

    fn my_outputs(&mut self) -> Parsed<Vec<Output>> {
        self.list(|this| {
            let start = this.start();
            if this.eat("*") {
                return Ok(Output {
                    value: this.made(start, ExprKind::Star(Vec::new())),
                    alias: None,
                });
            }
            let value = this.my_expr()?;
            let is_string = |this: &Self| this.kind(this.at) == Some(TokenKind::String);
            let alias = if this.eat("as") || this.is_name(this.at) || is_string(this) {
                Some(match is_string(this) {
                    true => this.my_string_name(),
                    false => this.name()?,
                })
            } else {
                None
            };
            Ok(Output { value, alias })
        })
    }

    /// `select a as 'the name'`
    fn my_string_name(&mut self) -> Name {
        let range = self.tokens[self.at].range.clone();
        let text = &self.sql[range.clone()];
        let quote = text.chars().next().unwrap_or('\'');
        let text = text.trim_matches(quote);
        let text = text.replace(&format!("{quote}{quote}"), &quote.to_string());
        self.at += 1;
        Name {
            text,
            quoted: true,
            range,
        }
    }

    fn my_order(&mut self) -> Parsed<Vec<Expr>> {
        self.list(|this| {
            let value = this.my_expr()?;
            this.eat_any(&["asc", "desc"]);
            Ok(value)
        })
    }

    // --- Tables ---

    /// A table and everything joined to it. Without a condition, what follows
    /// belongs to the table on the right: `a join (b join c on …)`.
    fn my_from(&mut self) -> Parsed<From> {
        let mut left = self.my_factor()?;
        for _ in 0..MAX_CHAIN {
            let natural = self.eat("natural");
            let outer = self.eat_any(&["left", "right"]);
            if outer {
                self.eat("outer");
            }
            let cross = !natural && !outer && self.is("cross");
            let is_join = if outer || natural {
                if !outer {
                    self.eat("inner");
                }
                self.expect("join")?;
                true
            } else {
                self.eat("straight_join")
                    || self.eat("join")
                    || self.eat_all(&["inner", "join"])
                    || self.eat_all(&["cross", "join"])
            };
            if !is_join {
                return Ok(left);
            }
            let right = match natural {
                true => self.my_factor()?,
                false => self.nested(Self::my_from)?,
            };
            let is_condition = self.is("on") && !self.are(&["on", "duplicate", "key"]);
            let condition = if natural {
                Condition::Natural
            } else if is_condition {
                self.at += 1;
                Condition::On(self.my_expr()?)
            } else if self.eat("using") {
                Condition::Using(self.names()?)
            } else if outer {
                return self.stop();
            } else if cross {
                Condition::Cross
            } else {
                Condition::Missing
            };
            left = From::Join(Box::new(Join {
                left,
                right,
                condition,
            }));
        }
        self.stop()
    }

    fn my_factor(&mut self) -> Parsed<From> {
        let start = self.start();
        // `{oj a left join b on …}`
        if self.eat("{") {
            self.expect("oj")?;
            let inner = self.nested(Self::my_from)?;
            self.expect("}")?;
            return Ok(inner);
        }
        let lateral = self.eat("lateral");
        if self.is("(") {
            let before = self.at;
            if self.starts_query(before) {
                self.at += 1;
                if let Ok(query) = self.nested(Self::my_query)
                    && self.eat(")")
                {
                    let alias = match self.eat("as") || self.is_name(self.at) {
                        true => Some(self.name()?),
                        false => None,
                    };
                    let columns = match alias.is_some() && self.is("(") {
                        true => self.names()?,
                        false => Vec::new(),
                    };
                    return Ok(From::Item(Box::new(Item {
                        source: Source::Query(Statement::Query(query)),
                        alias,
                        columns,
                        lateral,
                        range: start..self.end(),
                    })));
                }
            }
            // `(a, b)`, `((select 1) a join b)`
            self.at = before + 1;
            let mut tables = self.nested(|this| this.list(Self::my_from))?.into_iter();
            self.expect(")")?;
            let Some(first) = tables.next() else {
                return self.stop();
            };
            return Ok(tables.fold(first, |left, right| {
                From::Join(Box::new(Join {
                    left,
                    right,
                    condition: Condition::Missing,
                }))
            }));
        }
        if self.is("json_table") && self.is_at(self.at + 1, "(") {
            return self.my_json_table(start);
        }
        let path = self.path()?;
        // A function that gives back a table
        if self.is("(") {
            return self.stop();
        }
        if self.eat("partition") {
            self.names()?;
        }
        self.my_system_time()?;
        let alias = match self.eat("as") || self.is_name(self.at) {
            true => Some(self.name()?),
            false => None,
        };
        self.my_system_time()?;
        while self.is_any(&["use", "force", "ignore"]) {
            self.at += 1;
            if !self.eat_any(&["index", "key"]) {
                return self.stop();
            }
            if self.eat("for") {
                let known = self.eat("join")
                    || self.eat_all(&["order", "by"])
                    || self.eat_all(&["group", "by"]);
                if !known {
                    return self.stop();
                }
            }
            self.expect("(")?;
            if !self.eat(")") {
                self.list(Self::any_word)?;
                self.expect(")")?;
            }
            self.eat(",");
        }
        Ok(From::Item(Box::new(Item {
            source: Source::Table(path),
            alias,
            columns: Vec::new(),
            lateral: false,
            range: start..self.end(),
        })))
    }

    /// `for system_time as of …`, for tables that keep their history.
    fn my_system_time(&mut self) -> Parsed<()> {
        if !self.eat_all(&["for", "system_time"]) || self.eat("all") {
            return Ok(());
        }
        let moment = |this: &mut Self| {
            if this.is("transaction") || this.is("timestamp") {
                let is_word = this.kind(this.at + 1) != Some(TokenKind::String)
                    && !this.is_at(this.at + 1, "(");
                this.at += usize::from(is_word || this.is("transaction"));
            }
            this.my_bits()
        };
        if self.eat_all(&["as", "of"]) {
            moment(self)?;
            return Ok(());
        }
        let last = match self.eat("between") {
            true => "and",
            false => {
                self.expect("from")?;
                "to"
            }
        };
        moment(self)?;
        self.expect(last)?;
        moment(self)?;
        Ok(())
    }

    /// `json_table(value, '$[*]' columns (a int path '$.a', …)) as t`
    fn my_json_table(&mut self, start: usize) -> Parsed<From> {
        let name = self.any_word()?;
        self.expect("(")?;
        let value = self.my_expr()?;
        self.expect(",")?;
        self.my_expr()?;
        let mut columns = Vec::new();
        self.my_json_columns(&mut columns)?;
        self.expect(")")?;
        self.eat("as");
        let alias = Some(self.name()?);
        let call = Call {
            path: vec![name],
            arguments: vec![value],
            extra: Vec::new(),
            over: false,
            special: true,
        };
        Ok(From::Item(Box::new(Item {
            source: Source::Functions {
                calls: vec![self.made(start, ExprKind::Call(Box::new(call)))],
                ordinality: false,
                defined: true,
            },
            alias,
            columns,
            lateral: true,
            range: start..self.end(),
        })))
    }

    fn my_json_columns(&mut self, columns: &mut Vec<Name>) -> Parsed<()> {
        self.expect_all(&["columns", "("])?;
        loop {
            if self.eat("nested") {
                self.eat("path");
                if !self.eat_kind(TokenKind::String) {
                    return self.stop();
                }
                self.nested(|this| this.my_json_columns(columns))?;
            } else {
                columns.push(self.name()?);
                // Its type and what happens without a value
                let mut depth = 0;
                while !self.done() && (depth > 0 || !self.is_any(&[",", ")"])) {
                    depth += usize::from(self.is("("));
                    depth -= usize::from(self.is(")"));
                    self.at += 1;
                }
            }
            if !self.eat(",") {
                return self.expect(")");
            }
        }
    }

    // --- Changes ---

    fn my_insert(&mut self) -> Parsed<Insert> {
        self.at += 1;
        self.eat_any(&["low_priority", "delayed", "high_priority"]);
        self.eat("ignore");
        self.eat("into");
        let table = self.path()?;
        if self.eat("partition") {
            self.names()?;
        }
        let mut columns = Vec::new();
        if self.is("(") && !self.starts_query(self.at) {
            self.at += 1;
            if !self.eat(")") {
                columns = self.list(Self::my_target)?;
                self.expect(")")?;
            }
        }
        let start = self.start();
        let values = |this: &Self, rows| Query {
            with: With::default(),
            body: Body::Values(rows),
            order: Vec::new(),
            limit: Vec::new(),
            one_row: false,
            range: start..this.end(),
        };
        let rows = if self.eat_any(&["values", "value"]) {
            let rows = self.my_rows()?;
            values(self, rows)
        } else if columns.is_empty() && self.eat("set") {
            let mut row = Vec::new();
            for (path, value) in self.list(Self::my_assignment)? {
                columns.extend(path.into_iter().next_back());
                row.push(value);
            }
            values(self, vec![row])
        } else {
            self.my_query()?
        };
        let mut duplicate = None;
        let row = match self.eat("as") {
            true => {
                let name = self.name()?;
                let columns = match self.is("(") {
                    true => self.names()?,
                    false => Vec::new(),
                };
                Some((name, columns))
            }
            false => None,
        };
        if self.eat_all(&["on", "duplicate", "key", "update"]) {
            let set = self.list(Self::my_assignment)?;
            duplicate = Some(Duplicate { row, set });
        }
        Ok(Insert {
            with: With::default(),
            table,
            alias: None,
            columns,
            rows: Some(rows),
            conflict: None,
            duplicate,
            returning: self.my_returning()?,
        })
    }

    /// `a`, `t.a`
    fn my_target(&mut self) -> Parsed<Name> {
        match self.path()?.pop() {
            Some(name) => Ok(name),
            None => self.stop(),
        }
    }

    fn my_assignment(&mut self) -> Parsed<(Vec<Name>, Expr)> {
        let path = self.path()?;
        if !self.eat_symbols(":=") {
            self.expect("=")?;
        }
        Ok((path, self.my_value()?))
    }

    fn my_returning(&mut self) -> Parsed<Vec<Output>> {
        match self.eat("returning") {
            true => self.my_outputs(),
            false => Ok(Vec::new()),
        }
    }

    fn my_update(&mut self, with: With) -> Parsed<Modify> {
        let word = self.tokens[self.at].range.clone();
        self.expect("update")?;
        self.eat("low_priority");
        self.eat("ignore");
        let from = self.list(Self::my_from)?;
        self.expect("set")?;
        let set = self.list(Self::my_assignment)?;
        self.my_modify(with, word, Vec::new(), from, set)
    }

    fn my_delete(&mut self, with: With) -> Parsed<Modify> {
        let word = self.tokens[self.at].range.clone();
        self.expect("delete")?;
        self.eat("low_priority");
        self.eat("quick");
        self.eat("ignore");
        let targets = |this: &mut Self| {
            this.list(|this| {
                let path = this.path()?;
                this.eat_all(&[".", "*"]);
                Ok(path)
            })
        };
        if !self.eat("from") {
            let targets = targets(self)?;
            self.expect("from")?;
            let from = self.list(Self::my_from)?;
            return self.my_modify(with, word, targets, from, Vec::new());
        }
        let before = self.at;
        if let Ok(targets) = targets(self)
            && self.eat("using")
        {
            let from = self.list(Self::my_from)?;
            return self.my_modify(with, word, targets, from, Vec::new());
        }
        self.at = before;
        let from = match self.my_factor()? {
            From::Item(item) if matches!(item.source, Source::Table(_)) => From::Item(item),
            _ => return self.stop(),
        };
        self.my_modify(with, word, Vec::new(), vec![from], Vec::new())
    }

    fn my_modify(
        &mut self,
        with: With,
        word: Range<usize>,
        targets: Vec<Vec<Name>>,
        from: Vec<From>,
        set: Vec<(Vec<Name>, Expr)>,
    ) -> Parsed<Modify> {
        let end = self.end();
        let condition = match self.eat("where") {
            true => Some(self.my_expr()?),
            false => None,
        };
        let order = match self.eat_all(&["order", "by"]) {
            true => self.my_order()?,
            false => Vec::new(),
        };
        let limit = match self.eat("limit") {
            true => Some(self.my_bits()?),
            false => None,
        };
        Ok(Modify {
            with,
            word,
            targets,
            from,
            set,
            condition,
            order,
            limit,
            end,
            returning: self.my_returning()?,
        })
    }

    // --- Expressions ---

    fn my_expr(&mut self) -> Parsed<Expr> {
        self.nested(Self::my_or)
    }

    /// A chain of values with one of `operators` between them.
    fn my_chain(
        &mut self,
        next: impl Fn(&mut Self) -> Parsed<Expr>,
        operators: impl Fn(&mut Self) -> bool,
        make: impl Fn(Vec<Expr>) -> ExprKind,
    ) -> Parsed<Expr> {
        let start = self.start();
        let first = next(self)?;
        if !operators(self) {
            return Ok(first);
        }
        let mut parts = vec![first, next(self)?];
        while operators(self) {
            parts.push(next(self)?);
        }
        Ok(self.made(start, make(parts)))
    }

    fn my_or(&mut self) -> Parsed<Expr> {
        self.my_chain(
            Self::my_xor,
            // Between texts, the second one can also join them.
            |this| this.eat("or") || this.eat_symbols("||"),
            ExprKind::Other,
        )
    }

    fn my_xor(&mut self) -> Parsed<Expr> {
        self.my_chain(Self::my_and, |this| this.eat("xor"), ExprKind::Other)
    }

    fn my_and(&mut self) -> Parsed<Expr> {
        self.my_chain(
            Self::my_not,
            |this| this.eat("and") || this.eat_symbols("&&"),
            ExprKind::And,
        )
    }

    fn my_not(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.eat("not") {
            let inner = self.nested(Self::my_not)?;
            return Ok(self.made(start, ExprKind::Other(vec![inner])));
        }
        self.my_comparison()
    }

    fn my_comparison(&mut self) -> Parsed<Expr> {
        let start = self.start();
        let mut left = self.my_bits()?;
        for _ in 0..MAX_CHAIN {
            let operator = ["<=>", "<>", "!=", "<=", ">=", "=", "<", ">"]
                .into_iter()
                .find(|operator| self.eat_symbols(operator));
            if let Some(operator) = operator {
                if self.is_quantified() {
                    self.at += 1;
                    let right = self.my_parentheses()?;
                    left = self.made(start, ExprKind::Other(vec![left, right]));
                    continue;
                }
                let right = self.my_bits()?;
                let sides = Box::new((left, right));
                left = self.made(start, ExprKind::Binary(operator.to_owned(), sides));
                continue;
            }
            if self.eat("is") {
                self.eat("not");
                if !self.eat_any(&["null", "true", "false", "unknown"]) {
                    return self.stop();
                }
                left = self.made(start, ExprKind::Other(vec![left]));
                continue;
            }
            let before = self.at;
            let is_not = self.eat("not");
            let mut parts = vec![left];
            if self.eat("between") {
                parts.push(self.my_bits()?);
                self.expect("and")?;
                parts.push(self.my_bits()?);
            } else if self.eat("in") {
                parts.push(match self.is("(") {
                    true => self.my_parentheses()?,
                    // `in :ids`
                    false => self.my_placeholder()?,
                });
            } else if self.eat("like") {
                parts.push(self.my_bits()?);
                if self.eat("escape") {
                    parts.push(self.my_bits()?);
                }
            } else if self.eat_any(&["regexp", "rlike"])
                || (!is_not && self.eat_all(&["sounds", "like"]))
            {
                parts.push(self.my_bits()?);
            } else if !is_not && self.eat_all(&["member", "of"]) {
                parts.push(self.my_parentheses()?);
            } else {
                self.at = before;
                let left = parts.pop();
                return left.map_or_else(|| self.stop(), Ok);
            }
            left = self.made(start, ExprKind::Other(parts));
        }
        self.stop()
    }

    /// Everything that binds more strongly than a comparison. Which of these
    /// goes first makes no difference to any check.
    fn my_bits(&mut self) -> Parsed<Expr> {
        self.nested(|this| {
            this.my_chain(
                Self::my_unary,
                |this| {
                    let is_or = this.symbols(this.at, "||").is_some();
                    let is_and = this.symbols(this.at, "&&").is_some();
                    if is_or || is_and {
                        return false;
                    }
                    ["<<", ">>", "|", "&", "+", "-", "*", "/", "%", "^"]
                        .into_iter()
                        .any(|operator| this.eat_symbols(operator))
                        || this.eat_any(&["div", "mod"])
                },
                ExprKind::Other,
            )
        })
    }

    fn my_unary(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.eat_any(&["-", "+", "~", "!", "binary"]) {
            let inner = self.nested(Self::my_unary)?;
            return Ok(self.made(start, ExprKind::Other(vec![inner])));
        }
        let mut value = self.my_primary()?;
        for _ in 0..MAX_CHAIN {
            if self.eat("collate") {
                if !self.eat_kind(TokenKind::String) {
                    self.any_word()?;
                }
            } else if self.eat_symbols("->>") || self.eat_symbols("->") {
                // `a->'$.b'`
                if !self.eat_kind(TokenKind::String) {
                    return self.stop();
                }
            } else {
                return Ok(value);
            }
            value = self.made(start, ExprKind::Other(vec![value]));
        }
        self.stop()
    }

    /// `?`, `:name`, `${name}`
    fn my_placeholder(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.eat("?") {
            return Ok(self.made(start, ExprKind::Constant));
        }
        self.parameter()
    }

    /// A query, a value, or several.
    fn my_parentheses(&mut self) -> Parsed<Expr> {
        let start = self.start();
        if self.starts_query(self.at) {
            let before = self.at;
            self.at += 1;
            if let Ok(query) = self.nested(Self::my_query)
                && self.eat(")")
            {
                let query = Box::new(Statement::Query(query));
                return Ok(self.made(start, ExprKind::Query(query)));
            }
            self.at = before;
        }
        self.expect("(")?;
        let mut values = self.list(Self::my_expr)?;
        self.expect(")")?;
        match values.pop() {
            Some(value) if values.is_empty() => Ok(self.made(start, value.kind)),
            Some(value) => {
                values.push(value);
                Ok(self.made(start, ExprKind::Other(values)))
            }
            None => self.stop(),
        }
    }

    fn my_primary(&mut self) -> Parsed<Expr> {
        let start = self.start();
        let constant = |this: &Self| Ok(this.made(start, ExprKind::Constant));
        match self.kind(self.at) {
            Some(TokenKind::String) => {
                // Those next to each other are one.
                while self.eat_kind(TokenKind::String) {}
                return constant(self);
            }
            Some(TokenKind::Number) => {
                let number = self.text(self.at).parse();
                self.at += 1;
                let kind = number.map_or(ExprKind::Constant, ExprKind::Number);
                return Ok(self.made(start, kind));
            }
            Some(TokenKind::Symbol) if self.is("(") => return self.my_parentheses(),
            Some(TokenKind::Symbol) if self.is("@") => {
                self.my_variable()?;
                if self.eat_symbols(":=") {
                    let value = self.my_expr()?;
                    return Ok(self.made(start, ExprKind::Other(vec![value])));
                }
                return constant(self);
            }
            // `{d '2025-01-01'}`, `{fn now()}`
            Some(TokenKind::Symbol) if self.is("{") => {
                self.at += 1;
                self.name()?;
                let value = self.my_expr()?;
                self.expect("}")?;
                return Ok(self.made(start, ExprKind::Other(vec![value])));
            }
            // `.5`
            Some(TokenKind::Symbol)
                if self.is(".")
                    && self.kind(self.at + 1) == Some(TokenKind::Number)
                    && self.touches(self.at + 1) =>
            {
                self.at += 2;
                return constant(self);
            }
            Some(TokenKind::Symbol | TokenKind::Parameter) => return self.my_placeholder(),
            Some(TokenKind::Word | TokenKind::QuotedIdentifier) => {}
            Some(TokenKind::Comment | TokenKind::Semicolon) | None => return self.stop(),
        }
        let word = match self.kind(self.at) {
            Some(TokenKind::Word) => self.text(self.at).to_ascii_lowercase(),
            _ => String::new(),
        };
        let is_call = self.is_at(self.at + 1, "(");
        let is_before_string = self.kind(self.at + 1) == Some(TokenKind::String);
        match word.as_str() {
            "null" => {
                self.at += 1;
                return Ok(self.made(start, ExprKind::Null));
            }
            "true" | "false" => {
                self.at += 1;
                return constant(self);
            }
            "case" => {
                self.at += 1;
                return self.my_case(start);
            }
            "exists" if is_call => {
                self.at += 2;
                let query = self.nested(Self::my_query)?;
                self.expect(")")?;
                let query = Box::new(Statement::Query(query));
                return Ok(self.made(start, ExprKind::Exists(query)));
            }
            "row" if is_call => {
                self.at += 1;
                return self.my_parentheses();
            }
            "interval" => return self.my_interval(start),
            "match" => return self.my_match(start),
            "date" | "time" | "timestamp" if is_before_string => {
                self.at += 2;
                return constant(self);
            }
            // `_utf8mb4'text'`, `_binary 0x1F`
            _ if word.starts_with('_')
                && (is_before_string || self.kind(self.at + 1) == Some(TokenKind::Number)) =>
            {
                self.at += 1;
                return self.my_primary();
            }
            "next" | "previous" if self.is_at(self.at + 1, "value") => {
                self.at += 2;
                self.expect("for")?;
                self.path()?;
                return constant(self);
            }
            _ => {}
        }
        if !is_call && self.is_bare_function(self.at) {
            let name = self.any_word()?;
            let call = Call {
                path: vec![name],
                arguments: Vec::new(),
                extra: Vec::new(),
                over: false,
                special: true,
            };
            return Ok(self.made(start, ExprKind::Call(Box::new(call))));
        }
        if is_call && self.my_is_built_in(&word) {
            let name = self.any_word()?;
            self.at += 1;
            return self.my_call(start, vec![name], &word);
        }
        let path = self.path()?;
        if self.eat_all(&[".", "*"]) {
            return Ok(self.made(start, ExprKind::Star(path)));
        }
        if !self.eat("(") {
            return Ok(self.made(start, ExprKind::Column(path)));
        }
        self.my_call(start, path, "")
    }

    fn my_is_built_in(&self, word: &str) -> bool {
        self.grammar
            .mysql
            .is_some_and(|rules| (rules.is_built_in)(word))
    }

    fn my_case(&mut self, start: usize) -> Parsed<Expr> {
        let mut parts = Vec::new();
        if !self.is("when") {
            parts.push(self.my_expr()?);
        }
        while self.eat("when") {
            parts.push(self.my_expr()?);
            self.expect("then")?;
            parts.push(self.my_expr()?);
        }
        if self.eat("else") {
            parts.push(self.my_expr()?);
        }
        self.expect("end")?;
        Ok(self.made(start, ExprKind::Other(parts)))
    }

    /// `interval 1 day`, or the function `interval(5, 1, 10)`
    fn my_interval(&mut self, start: usize) -> Parsed<Expr> {
        self.at += 1;
        let before = self.at;
        if self.eat("(") {
            let values = self.list(Self::my_expr);
            if let Ok(values) = values
                && self.eat(")")
                && values.len() > 1
            {
                return Ok(self.made(start, ExprKind::Other(values)));
            }
            self.at = before;
        }
        let value = self.my_expr()?;
        match self.eat_any(UNITS) {
            true => Ok(self.made(start, ExprKind::Other(vec![value]))),
            false => self.stop(),
        }
    }

    /// `match (a, b) against ('x' in boolean mode)`
    fn my_match(&mut self, start: usize) -> Parsed<Expr> {
        self.at += 1;
        let in_parentheses = self.eat("(");
        let mut parts = self.list(|this| {
            let start = this.start();
            let path = this.path()?;
            Ok(this.made(start, ExprKind::Column(path)))
        })?;
        if in_parentheses {
            self.expect(")")?;
        }
        self.expect_all(&["against", "("])?;
        parts.push(self.my_bits()?);
        if !self.eat_all(&["in", "boolean", "mode"]) {
            self.eat_all(&["in", "natural", "language", "mode"]);
            self.eat_all(&["with", "query", "expansion"]);
        }
        self.expect(")")?;
        Ok(self.made(start, ExprKind::Other(parts)))
    }

    /// Behind the opening parenthesis of a function. `word` is empty if it
    /// isn't built in.
    fn my_call(&mut self, start: usize, path: Vec<Name>, word: &str) -> Parsed<Expr> {
        // With a space before the parenthesis, it can be another function.
        let is_joined = self.touches(self.at - 1);
        let mut call = Call {
            path,
            arguments: Vec::new(),
            extra: Vec::new(),
            over: false,
            special: !is_joined,
        };
        match word {
            "cast" => {
                let value = self.my_expr()?;
                if self.eat_all(&["at", "time", "zone"]) {
                    self.eat("interval");
                    if !self.eat_kind(TokenKind::String) {
                        return self.stop();
                    }
                }
                self.expect("as")?;
                self.my_type()?;
                self.expect(")")?;
                // Its name isn't that of the column.
                return Ok(self.made(start, ExprKind::Other(vec![value])));
            }
            "convert" => {
                let value = self.my_expr()?;
                if self.eat("using") {
                    self.any_word()?;
                } else {
                    self.expect(",")?;
                    self.my_type()?;
                }
                self.expect(")")?;
                return Ok(self.made(start, ExprKind::Other(vec![value])));
            }
            // The column of the row that is to be inserted
            "values" => {
                self.path()?;
                self.expect(")")?;
                return Ok(self.made(start, ExprKind::Constant));
            }
            "extract" => {
                if !self.eat_any(UNITS) {
                    return self.stop();
                }
                self.expect("from")?;
            }
            "timestampadd" | "timestampdiff" => {
                if !self.eat_any(UNITS) {
                    return self.stop();
                }
                self.expect(",")?;
            }
            "get_format" => {
                self.at += 1;
                self.expect(",")?;
            }
            "trim" => {
                self.eat_any(&["both", "leading", "trailing"]);
                self.eat("from");
            }
            _ => {}
        }
        if self.eat("*") {
            self.expect(")")?;
        } else if !self.eat(")") {
            if !self.eat_any(&["distinct", "distinctrow"]) {
                self.eat("all");
            }
            loop {
                // `position(a in b)` takes no operators as weak as `in`.
                call.arguments.push(match word {
                    "position" => self.my_bits()?,
                    _ => self.my_expr()?,
                });
                let goes_on = self.eat(",")
                    || match word {
                        "position" => self.eat("in"),
                        "trim" => self.eat("from"),
                        "substring" | "substr" | "mid" => self.eat_any(&["from", "for"]),
                        _ => false,
                    };
                if !goes_on {
                    break;
                }
            }
            self.my_call_ending(word, &mut call)?;
            self.expect(")")?;
        }
        if self.eat_all(&["within", "group", "(", "order", "by"]) {
            call.extra.extend(self.my_order()?);
            self.expect(")")?;
        }
        if self.eat("from") && !self.eat_any(&["first", "last"]) {
            // It was the `from` of the query.
            self.at -= 1;
        }
        if self.is_any(&["respect", "ignore"]) && self.is_at(self.at + 1, "nulls") {
            self.at += 2;
        }
        if self.eat("over") {
            call.over = true;
            if self.is("(") {
                call.extra.extend(self.my_window()?);
            } else {
                self.name()?;
            }
        }
        Ok(self.made(start, ExprKind::Call(Box::new(call))))
    }

    /// What some functions have behind their values.
    fn my_call_ending(&mut self, word: &str, call: &mut Call) -> Parsed<()> {
        match word {
            "group_concat" | "json_arrayagg" | "json_objectagg" => {
                if self.eat_all(&["order", "by"]) {
                    call.extra.extend(self.my_order()?);
                }
                if self.eat("separator") && !self.eat_kind(TokenKind::String) {
                    return self.stop();
                }
                if self.eat("limit") {
                    self.my_bits()?;
                    if self.eat_any(&[",", "offset"]) {
                        self.my_bits()?;
                    }
                }
            }
            "char" if self.eat("using") => {
                self.any_word()?;
            }
            "weight_string" if self.eat("as") => self.my_type()?,
            // `returning int default 0 on empty`
            "json_value" => {
                let mut depth = 0;
                while !self.done() && (depth > 0 || !self.is(")")) {
                    depth += usize::from(self.is("("));
                    depth -= usize::from(self.is(")"));
                    self.at += 1;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// `(partition by … order by … rows …)`
    fn my_window(&mut self) -> Parsed<Vec<Expr>> {
        self.expect("(")?;
        let mut parts = Vec::new();
        if self.is_name(self.at) && !self.is_any(&["rows", "range", "groups"]) {
            self.at += 1;
        }
        if self.eat_all(&["partition", "by"]) {
            parts.extend(self.list(Self::my_expr)?);
        }
        if self.eat_all(&["order", "by"]) {
            parts.extend(self.my_order()?);
        }
        if self.eat_any(&["rows", "range", "groups"]) {
            if self.eat("between") {
                self.my_frame_end()?;
                self.expect("and")?;
            }
            self.my_frame_end()?;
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

    fn my_frame_end(&mut self) -> Parsed<()> {
        if self.eat_all(&["current", "row"]) {
            return Ok(());
        }
        if !self.eat("unbounded") {
            self.my_bits()?;
        }
        match self.eat_any(&["preceding", "following"]) {
            true => Ok(()),
            false => self.stop(),
        }
    }

    /// The type behind `cast(… as`.
    fn my_type(&mut self) -> Parsed<()> {
        if self.kind(self.at) != Some(TokenKind::Word) {
            return self.stop();
        }
        self.at += 1;
        self.eat_any(&["precision", "integer", "int", "varying"]);
        if self.eat("(") {
            loop {
                if !self.eat_kind(TokenKind::Number) {
                    return self.stop();
                }
                if !self.eat(",") {
                    break;
                }
            }
            self.expect(")")?;
        }
        if self.eat("charset") || self.eat_all(&["character", "set"]) {
            self.any_word()?;
        }
        self.eat("array");
        Ok(())
    }
}
