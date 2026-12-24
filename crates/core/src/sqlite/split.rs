//! Splits a script the way the `sqlite3` program does. A trigger holds whole
//! statements, and ends with a semicolon, `end`, and another semicolon.

use super::dialect::RULES;
use crate::dialect::{Statement, TokenKind, tokens};

/// How much of `create temp trigger` has been read.
#[derive(Clone, Copy, PartialEq)]
enum Header {
    Start,
    Create,
    Trigger,
    /// In a trigger, right behind a semicolon.
    Closed,
    /// In a trigger, behind that and `end`.
    Ending,
    Other,
}

impl Header {
    fn after(self, word: &str) -> Self {
        let is = |other: &str| word.eq_ignore_ascii_case(other);
        match self {
            // `explain query plan create trigger` works too.
            Self::Start if is("explain") || is("query") || is("plan") => Self::Start,
            Self::Start if is("create") => Self::Create,
            Self::Create if is("temp") || is("temporary") => Self::Create,
            Self::Create if is("trigger") => Self::Trigger,
            Self::Start | Self::Create | Self::Other => Self::Other,
            Self::Closed if is("end") => Self::Ending,
            Self::Trigger | Self::Closed | Self::Ending => Self::Trigger,
        }
    }
}

pub(super) fn split(sql: &str) -> Vec<Statement> {
    let mut statements = Vec::new();
    let (mut start, mut body, mut end) = (None, None, 0);
    let mut header = Header::Start;
    for token in tokens(sql, &RULES) {
        let begin = *start.get_or_insert(token.range.start);
        match token.kind {
            TokenKind::Comment => {}
            TokenKind::Semicolon => match header {
                Header::Trigger | Header::Closed => {
                    header = Header::Closed;
                }
                _ => {
                    statements.extend(body.map(|body| Statement {
                        range: begin..end,
                        body: body..end,
                        end: token.range.end,
                    }));
                    (start, body, header) = (None, None, Header::Start);
                    continue;
                }
            },
            _ => {
                header = header.after(&sql[token.range.clone()]);
                body.get_or_insert(token.range.start);
            }
        }
        end = token.range.end;
    }
    if let (Some(start), Some(body)) = (start, body) {
        statements.push(Statement {
            range: start..end,
            body: body..end,
            end: sql.len(),
        });
    }
    statements
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(sql: &str, expected: &[&str]) {
        let statements = split(sql);
        let texts: Vec<_> = statements
            .iter()
            .map(|one| &sql[one.range.clone()])
            .collect();
        assert_eq!(texts, expected);
        let ends = statements
            .windows(2)
            .all(|pair| pair[0].end <= pair[1].range.start);
        assert!(ends);
    }

    #[test]
    fn splits_at_semicolons() {
        check("", &[]);
        check(";; -- a\n;", &[]);
        check(
            "select ';'; select [;], `;`, \";\" -- ;\n; 3",
            &["select ';'", "select [;], `;`, \";\" -- ;", "3"],
        );
        // Parentheses that stay open don't hold on to the rest.
        check("select (1; select 2", &["select (1", "select 2"]);
        check(
            "begin; insert into a values (1); end; 2",
            &["begin", "insert into a values (1)", "end", "2"],
        );
    }

    #[test]
    fn keeps_triggers_whole() {
        let trigger = "create trigger t after insert on a begin select case when 1 then 2 end; \
                       update a set b = 1; end";
        check(&format!("{trigger}; select 1"), &[trigger, "select 1"]);
        let named =
            "CREATE TEMP TRIGGER \"end\" AFTER DELETE ON a BEGIN DELETE FROM b; /* ; */ END";
        check(&format!("{named} ;2"), &[named, "2"]);
        let explained = "explain query plan create trigger t delete on a begin select 1; end";
        check(&format!("{explained}; 2"), &[explained, "2"]);
        check(
            "create table trigger_a (b); 2",
            &["create table trigger_a (b)", "2"],
        );
    }

    #[test]
    fn agrees_with_sqlite_on_where_a_statement_ends() {
        let scripts = [
            "create trigger t after insert on a begin select 1; end;",
            "create trigger t after insert on a begin select 1; ",
            "create trigger t after insert on a begin select 1; end ; ;",
            "create temp table t (a);",
            "select 1",
            "select '",
        ];
        for script in scripts {
            let text = std::ffi::CString::new(script).unwrap();
            // SAFETY: the text ends with a zero.
            let is_complete = unsafe { rusqlite::ffi::sqlite3_complete(text.as_ptr()) } == 1;
            let marked = format!("{script}\u{1}");
            let last = split(&marked).pop().unwrap();
            assert_eq!(&marked[last.range] == "\u{1}", is_complete, "{script}");
        }
    }
}
