use std::ops::Range;

use super::lexer::{LexRules, TokenKind, tokens};

/// One statement of a longer text, as byte ranges into it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    /// The statement with its leading comments, which can hold hints, but
    /// without surrounding white space and without the semicolon.
    pub range: Range<usize>,
    /// The same without leading comments.
    pub body: Range<usize>,
    /// Up to and including the semicolon, or to the end of the text.
    pub end: usize,
}

/// Splits `sql` at its semicolons, following the rules `psql` uses.
/// Pieces that are empty or only hold comments are left out.
pub fn split(sql: &str, rules: &LexRules) -> Vec<Statement> {
    let mut statements = Vec::new();
    let mut current: Option<Current> = None;
    for token in tokens(sql, rules) {
        let statement = current.get_or_insert_with(|| Current::new(token.range.start));
        if token.kind == TokenKind::Semicolon && !statement.is_nested() {
            statements.extend(statement.finish(token.range.end));
            current = None;
            continue;
        }
        statement.end = token.range.end;
        match token.kind {
            TokenKind::Comment => continue,
            TokenKind::Word if rules.routine_bodies => statement.word(&sql[token.range.clone()]),
            TokenKind::Symbol => statement.symbol(sql.as_bytes()[token.range.start]),
            _ => {}
        }
        statement.body.get_or_insert(token.range.start);
    }
    statements.extend(current.and_then(|statement| statement.finish(sql.len())));
    statements
}

/// The statement at a cursor position: the one it is in or directly behind,
/// otherwise the next one, otherwise the last.
pub fn statement_at(statements: &[Statement], offset: usize) -> Option<&Statement> {
    statements
        .iter()
        .find(|statement| offset <= statement.end)
        .or(statements.last())
}

/// The statement being read.
struct Current {
    start: usize,
    end: usize,
    body: Option<usize>,
    parens: usize,
    words: usize,
    header: Header,
    /// Open `begin` and `case` blocks in the body of a routine.
    blocks: usize,
}

/// How much of `create [or replace] function` has been read.
#[derive(PartialEq)]
enum Header {
    Start,
    Create,
    CreateOr,
    Routine,
    Other,
}

impl Current {
    fn new(start: usize) -> Self {
        Self {
            start,
            end: start,
            body: None,
            parens: 0,
            words: 0,
            header: Header::Start,
            blocks: 0,
        }
    }

    fn is_nested(&self) -> bool {
        self.parens > 0 || self.blocks > 0
    }

    fn symbol(&mut self, symbol: u8) {
        match symbol {
            b'(' => self.parens += 1,
            b')' => self.parens = self.parens.saturating_sub(1),
            _ => {}
        }
    }

    fn word(&mut self, word: &str) {
        let is = |keyword: &str| word.eq_ignore_ascii_case(keyword);
        self.words += 1;
        if self.header != Header::Routine {
            self.header = match self.header {
                Header::Start if is("create") => Header::Create,
                Header::Create if is("or") => Header::CreateOr,
                Header::CreateOr if is("replace") => Header::Create,
                Header::Create if is("function") || is("procedure") => Header::Routine,
                _ => Header::Other,
            };
        } else if self.parens == 0 {
            if is("begin") || (is("case") && self.blocks > 0) {
                self.blocks += 1;
            } else if is("end") {
                self.blocks = self.blocks.saturating_sub(1);
            }
        }
    }

    fn finish(&self, end: usize) -> Option<Statement> {
        let body = self.body?;
        Some(Statement {
            range: self.start..self.end,
            body: body..self.end,
            end,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::postgres::RULES;

    const MYSQL_LIKE: LexRules = LexRules {
        nested_comments: false,
        hash_comments: true,
        dollar_quotes: false,
        escape_strings: false,
        backslash_in_strings: true,
        double_quoted_strings: true,
        backtick_identifiers: true,
        bracket_identifiers: false,
        routine_bodies: false,
        mysql: true,
        sqlite: false,
    };

    fn pieces<'a>(sql: &'a str, rules: &LexRules) -> Vec<&'a str> {
        let statements = split(sql, rules);
        for pair in statements.windows(2) {
            assert!(pair[0].end <= pair[1].range.start, "{sql}");
        }
        statements
            .into_iter()
            .map(|statement| &sql[statement.range])
            .collect()
    }

    #[track_caller]
    fn check(sql: &str, expected: &[&str]) {
        assert_eq!(pieces(sql, &RULES), expected, "{sql}");
    }

    #[test]
    fn plain_statements() {
        check("", &[]);
        check("  \n ", &[]);
        check(";;  ; ", &[]);
        check("select 1", &["select 1"]);
        check("select 1;", &["select 1"]);
        check(" select 1 ;\n\nselect 2 ", &["select 1", "select 2"]);
        check("select '🦦;ž';select é;", &["select '🦦;ž'", "select é"]);
    }

    #[test]
    fn strings() {
        check("select ';'; select 2", &["select ';'", "select 2"]);
        check("select 'it''s;'; 2", &["select 'it''s;'", "2"]);
        // A backslash means nothing in a plain string …
        check(r"select 'a\'; 2", &[r"select 'a\'", "2"]);
        check(r"select U&'\0061\'; 2", &[r"select U&'\0061\'", "2"]);
        // … but escapes the quote in an E string.
        check(r"select E'a\';b'; 2", &[r"select E'a\';b'", "2"]);
        check(r"select e'\\'; 2", &[r"select e'\\'", "2"]);
        check(r"select e'\''; 2", &[r"select e'\''", "2"]);
        // The E must stand alone.
        check(r"select date'a\'; 2", &[r"select date'a\'", "2"]);
        // An E string goes on over a line break.
        check("select E'a'\n'\\';b'; 2", &["select E'a'\n'\\';b'", "2"]);
        check(
            "select E'a' -- c\n'\\';b'; 2",
            &["select E'a' -- c\n'\\';b'", "2"],
        );
        check("select E'a' '\\'; 2", &["select E'a' '\\'", "2"]);
    }

    #[test]
    fn dollar_quotes() {
        check("select $$a;b$$; 2", &["select $$a;b$$", "2"]);
        check(
            "select $x$a;$$;$y$;$x$; 2",
            &["select $x$a;$$;$y$;$x$", "2"],
        );
        check("do $é$;$é$; 2", &["do $é$;$é$", "2"]);
        // Parameters and names with a dollar sign don't open one.
        check("select $1;select $2", &["select $1", "select $2"]);
        check("select a$b$; select c$b$", &["select a$b$", "select c$b$"]);
        check("select $1$; 2", &["select $1$", "2"]);
        // Tags are case sensitive.
        check("select $a$;$A$;$a$; 2", &["select $a$;$A$;$a$", "2"]);
    }

    #[test]
    fn comments() {
        check("select 1 -- a;b\n; 2", &["select 1 -- a;b", "2"]);
        check("select 1 /* ; */; 2", &["select 1 /* ; */", "2"]);
        check(
            "select /* a /* ; */ ; */ 1; 2",
            &["select /* a /* ; */ ; */ 1", "2"],
        );
        check("select 1 /* ' */; 2", &["select 1 /* ' */", "2"]);
        check("select 1 -- '\n; 2", &["select 1 -- '", "2"]);
        check("select 1*--;\n2; 3", &["select 1*--;\n2", "3"]);
        check("select 1e--;\n2; 3", &["select 1e--;\n2", "3"]);
        check("-- only; a comment", &[]);
        check("select 1; -- the end", &["select 1"]);
        check("/*+ hint */ select 1", &["/*+ hint */ select 1"]);
        let sql = "-- first\nselect 1";
        assert_eq!(&sql[split(sql, &RULES)[0].body.clone()], "select 1");
    }

    #[test]
    fn quoted_identifiers() {
        check("select \"a;b\"; 2", &["select \"a;b\"", "2"]);
        check("select \"a\"\";b\"; 2", &["select \"a\"\";b\"", "2"]);
        check("select \"'\"; '2'", &["select \"'\"", "'2'"]);
        check("select U&\"a;\"; 2", &["select U&\"a;\"", "2"]);
    }

    #[test]
    fn semicolons_inside_a_statement() {
        let rule =
            "create rule r as on insert to t do also (insert into a values (1); delete from b)";
        check(&format!("{rule}; select 2"), &[rule, "select 2"]);
        let body = "create or replace function f(a int) returns int language sql \
                    begin atomic select case when a > 1 then 1 else 2 end; select 2; end";
        check(&format!("{body}; select 2"), &[body, "select 2"]);
        let procedure = "CREATE PROCEDURE p() BEGIN ATOMIC INSERT INTO t VALUES (1); END";
        check(&format!("{procedure}; select 2"), &[procedure, "select 2"]);
        // Everywhere else these words mean nothing.
        check(
            "begin; select 1; end; 2",
            &["begin", "select 1", "end", "2"],
        );
        check("create table begin (); 2", &["create table begin ()", "2"]);
        check("select 1); 2", &["select 1)", "2"]);
    }

    #[test]
    fn unfinished_text_is_one_statement() {
        for open in [
            "'a;b",
            "E'a\\",
            "$x$ a; $",
            "/* a; /* */ b;",
            "\"a;",
            "(a; b",
        ] {
            let sql = format!("select 1; select {open}");
            let expected = format!("select {open}");
            // An unclosed comment still belongs to the statement it is in.
            check(&sql, &["select 1", &expected]);
        }
    }

    #[test]
    fn other_databases() {
        let sql =
            "select \"a;\\\";\"; select `;`; select 1 # ;\n; select '\\';'; /* /* */ select 2";
        assert_eq!(
            pieces(sql, &MYSQL_LIKE),
            [
                "select \"a;\\\";\"",
                "select `;`",
                "select 1 # ;",
                "select '\\';'",
                "/* /* */ select 2"
            ]
        );
    }

    #[test]
    fn finds_the_statement_at_the_cursor() {
        let sql = "select 1;\n\nselect 2;\n-- end";
        let statements = split(sql, &RULES);
        let at = |offset| &sql[statement_at(&statements, offset).unwrap().range.clone()];
        assert_eq!(at(0), "select 1");
        assert_eq!(at(9), "select 1");
        assert_eq!(at(10), "select 2");
        assert_eq!(at(sql.len()), "select 2");
        assert_eq!(statement_at(&[], 0), None);
    }

    #[test]
    fn every_cut_of_a_text_is_handled() {
        let sql = "select E'\\'é' /* /* */ ; */, $é$;$é$, U&\"🦦\", 1e-5; create function f() \
                   begin atomic select 1; end; # $1 `a` [b]";
        for rules in [&RULES, &MYSQL_LIKE] {
            for (start, _) in sql.char_indices() {
                for (len, _) in sql[start..].char_indices() {
                    pieces(&sql[start..start + len], rules);
                }
            }
        }
    }
}
