//! Splits a script the way the `mysql` program does, with `delimiter`, and
//! also understands the bodies of routines without it.

use super::dialect::RULES;
use crate::dialect::{Statement, Token, TokenKind, tokens};

pub(super) fn split(sql: &str) -> Vec<Statement> {
    let mut statements = Vec::new();
    // Empty means the semicolon.
    let mut delimiter = String::new();
    let mut at = 0;
    while at < sql.len() {
        let (statement, next) = match new_delimiter(sql, at) {
            Some((new, next)) => {
                delimiter = new;
                (None, next)
            }
            None if delimiter.is_empty() => until_semicolon(sql, at),
            None => until_delimiter(sql, at, &delimiter),
        };
        statements.extend(statement);
        at = next;
    }
    statements
}

/// The tokens from a position on, with their place in the whole text.
fn tokens_from(sql: &str, at: usize) -> impl Iterator<Item = Token> + '_ {
    tokens(&sql[at..], &RULES).map(move |token| Token {
        range: token.range.start + at..token.range.end + at,
        ..token
    })
}

/// Reads `delimiter //`, which takes up the rest of its line, and returns what
/// it sets with the start of the next line.
fn new_delimiter(sql: &str, at: usize) -> Option<(String, usize)> {
    let word = tokens_from(sql, at).find(|token| token.kind != TokenKind::Comment)?;
    if !sql[word.range.clone()].eq_ignore_ascii_case("delimiter") {
        return None;
    }
    let rest = &sql[word.range.end..];
    let line = rest.split('\n').next().unwrap_or_default();
    let new = line.split_whitespace().next()?;
    let new = if new == ";" { "" } else { new };
    Some((new.to_owned(), word.range.end + line.len()))
}

/// Puts the ranges of a statement together, token by token.
#[derive(Default)]
struct Reading {
    start: Option<usize>,
    body: Option<usize>,
    end: usize,
}

impl Reading {
    /// Takes in a token up to `end`.
    fn add(&mut self, token: &Token, end: usize) {
        if end <= token.range.start {
            return;
        }
        self.start.get_or_insert(token.range.start);
        if token.kind != TokenKind::Comment {
            self.body.get_or_insert(token.range.start);
        }
        self.end = end;
    }

    fn finish(self, end: usize) -> (Option<Statement>, usize) {
        let statement = self.start.zip(self.body).map(|(start, body)| Statement {
            range: start..self.end,
            body: body..self.end,
            end,
        });
        (statement, end)
    }
}

fn until_delimiter(sql: &str, at: usize, delimiter: &str) -> (Option<Statement>, usize) {
    let mut reading = Reading::default();
    for token in tokens_from(sql, at) {
        let can_hold_it = matches!(
            token.kind,
            TokenKind::Word | TokenKind::Number | TokenKind::Semicolon | TokenKind::Parameter
        ) || (token.kind == TokenKind::Symbol && token.range.len() == 1);
        // It can start in the middle of a word, as in `end$$`, or go on behind.
        let found = can_hold_it
            .then(|| sql[token.range.start..].find(delimiter))
            .flatten()
            .map(|offset| token.range.start + offset)
            .filter(|found| *found < token.range.end);
        reading.add(&token, found.unwrap_or(token.range.end));
        if let Some(found) = found {
            return reading.finish(found + delimiter.len());
        }
    }
    reading.finish(sql.len())
}

fn until_semicolon(sql: &str, at: usize) -> (Option<Statement>, usize) {
    let mut reading = Reading::default();
    let mut blocks = Blocks::default();
    for token in tokens_from(sql, at) {
        let text = &sql[token.range.clone()];
        match token.kind {
            TokenKind::Comment => {}
            TokenKind::Semicolon if blocks.open == 0 => return reading.finish(token.range.end),
            TokenKind::Word => {
                let behind = &sql[token.range.end..];
                blocks.word(&text.to_ascii_lowercase(), behind);
            }
            _ => blocks.other(text),
        }
        reading.add(&token, token.range.end);
    }
    reading.finish(sql.len())
}

/// Counts what has to be closed by an `end` before a semicolon counts.
#[derive(Default)]
struct Blocks {
    open: usize,
    header: Header,
    before: String,
}

/// How much of `create definer = a@b procedure` has been read.
#[derive(Default, PartialEq)]
enum Header {
    #[default]
    Start,
    /// Behind `create` or `alter`.
    Definition,
    /// Behind `begin`, which is a transaction unless `not atomic` follows.
    Begin,
    Routine,
    Other,
}

impl Blocks {
    fn word(&mut self, word: &str, behind: &str) {
        match self.header {
            Header::Start => {
                self.header = match word {
                    "create" | "alter" => Header::Definition,
                    "begin" => Header::Begin,
                    _ => Header::Other,
                }
            }
            Header::Begin => {
                self.header = Header::Other;
                if word == "not" {
                    self.header = Header::Routine;
                    self.open = 1;
                }
            }
            // The name of a definer can come in between.
            Header::Definition => match word {
                "procedure" | "function" | "trigger" | "event" | "package" => {
                    self.header = Header::Routine;
                }
                "table" | "view" | "index" | "database" | "schema" | "user" | "role" | "server"
                | "sequence" | "tablespace" | "instance" | "logfile" => {
                    self.header = Header::Other;
                }
                _ => {}
            },
            Header::Routine if !matches!(self.before.as_str(), "." | "@") => {
                self.body(word, behind);
            }
            Header::Routine | Header::Other => {}
        }
        word.clone_into(&mut self.before);
    }

    fn other(&mut self, text: &str) {
        if self.header == Header::Start {
            self.header = Header::Other;
        }
        text.clone_into(&mut self.before);
    }

    fn body(&mut self, word: &str, behind: &str) {
        let behind = behind.trim_start();
        if self.before == "end" {
            // `end if` closes the same as `end`, which was counted already.
            return;
        }
        match word {
            "begin" | "case" | "loop" | "while" => self.open += 1,
            // Not the function.
            "repeat" if !behind.starts_with('(') => self.open += 1,
            "if" if starts_block(behind) => self.open += 1,
            "end" => self.open = self.open.saturating_sub(1),
            _ => {}
        }
    }
}

/// Whether an `if` with this behind it needs an `end if`, unlike the function
/// `if(a, b, c)` and `if exists name`.
fn starts_block(behind: &str) -> bool {
    let mut depth = 0;
    let mut words = tokens(behind, &RULES).filter(|token| token.kind != TokenKind::Comment);
    let Some(first) = words.next() else {
        return false;
    };
    let is = |token: &Token, word: &str| behind[token.range.clone()].eq_ignore_ascii_case(word);
    if !is(&first, "(") {
        let mut next = Some(first);
        if next.as_ref().is_some_and(|token| is(token, "not")) {
            next = words.next();
        }
        // `exists` with a query is a condition, with a name it isn't.
        return match next {
            Some(token) if is(&token, "exists") => {
                words.next().is_some_and(|token| is(&token, "("))
            }
            _ => true,
        };
    }
    for token in words {
        match &behind[token.range.clone()] {
            "(" => depth += 1,
            ")" if depth == 0 => return true,
            ")" => depth -= 1,
            "," if depth == 0 => return false,
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(sql: &str, expected: &[&str]) {
        let statements = split(sql);
        for pair in statements.windows(2) {
            assert!(pair[0].end <= pair[1].range.start, "{sql}");
        }
        let pieces: Vec<_> = statements
            .into_iter()
            .map(|statement| &sql[statement.range])
            .collect();
        assert_eq!(pieces, expected, "{sql}");
    }

    #[test]
    fn plain_statements() {
        check("", &[]);
        check(" ; ;; ", &[]);
        check("select 1; select 2", &["select 1", "select 2"]);
        check("select 1);\n2", &["select 1)", "2"]);
        check(
            r#"select "a;\";"; select `;`, '\';'; 3"#,
            &[r#"select "a;\";""#, "select `;`, '\\';'", "3"],
        );
        let sql = "-- first\nselect 1 ;";
        assert_eq!(&sql[split(sql)[0].body.clone()], "select 1");
    }

    #[test]
    fn comments() {
        check("select 1 -- a;b\n; 2", &["select 1 -- a;b", "2"]);
        check("select 1 # a;b\n; 2", &["select 1 # a;b", "2"]);
        // Without a space it is two minus signs.
        check("select 1--1; 2", &["select 1--1", "2"]);
        check("select 1 --; 2", &["select 1 --", "2"]);
        check("# only; a comment", &[]);
        // This one is run.
        check(
            "/*!40101 set names utf8 */;\n/*M! select ';' */; /* ; */",
            &["/*!40101 set names utf8 */", "/*M! select ';' */"],
        );
        check("select /*! '*/;' */ 1; 2", &["select /*! '*/;' */ 1", "2"]);
    }

    #[test]
    fn delimiters() {
        check(
            "select 1;\nDELIMITER //\ncreate procedure p() begin select 1; end//\n\
             select 2 //\ndelimiter ;\nselect 3; select 4",
            &[
                "select 1",
                "create procedure p() begin select 1; end",
                "select 2",
                "select 3",
                "select 4",
            ],
        );
        check(
            "delimiter $$\nbegin; end$$ select '$$', `$$` /* $$ */$$\ndelimiter ;",
            &["begin; end", "select '$$', `$$` /* $$ */"],
        );
        check("delimiter ;;\nselect 1; 2;;3", &["select 1; 2", "3"]);
        check("delimiter", &["delimiter"]);
        check("delimiter |", &[]);
        check(
            "select delimiter\n; 2",
            &["select delimiter\n", "2"].map(str::trim_end),
        );
    }

    #[test]
    fn routine_bodies() {
        for body in [
            "create procedure p() begin select 1; select 2; end",
            "CREATE DEFINER=`a;b`@`%` PROCEDURE IF NOT EXISTS p(a int) BEGIN \
             IF a > 1 THEN SELECT 1; ELSEIF a THEN SELECT IF(a, 1, 2); END IF; \
             WHILE a DO SET a = a - 1; END WHILE; l: LOOP LEAVE l; END LOOP; \
             REPEAT SET a = 1; UNTIL a END REPEAT; \
             CASE a WHEN 1 THEN SELECT CASE 1 WHEN 1 THEN 2 END; END CASE; END",
            "create trigger t before insert on x for each row \
             if (new.a > 1) then set new.a = repeat('x', 3); end if",
            "create or replace definer = current_user function f() returns int \
             begin drop table if exists x; if not exists (select 1) then return 1; end if; \
             return new.begin; end",
            "create event e on schedule every 1 day ends '2030-01-01' do begin select 1; end",
            "begin not atomic select 1; end",
        ] {
            check(&format!("{body}; select 2"), &[body, "select 2"]);
        }
        check(
            "create procedure p() select 1; 2",
            &["create procedure p() select 1", "2"],
        );
        check("begin; select 1; 2", &["begin", "select 1", "2"]);
        check(
            "create table begin (`case` int); 2",
            &["create table begin (`case` int)", "2"],
        );
    }

    #[test]
    fn every_cut_of_a_text_is_handled() {
        let sql = "delimiter $$\nselect 'é' /*! a '🦦' */ $$ create procedure p() begin if (a) \
                   then select `é`; end if; end$$\ndelimiter ;\n# x\nselect \"\\é\" -- y";
        for (start, _) in sql.char_indices() {
            for (len, _) in sql[start..].char_indices() {
                split(&sql[start..start + len]);
            }
        }
    }
}
