//! Lets the server read a statement without running it.
//!
//! Preparing isn't free of effects. For `round(1.5, f(1))` both servers want to
//! know the second value at once, and work it out: MySQL sets variables in
//! there, and MariaDB also sleeps, counts, and runs stored functions. So only
//! statements get there in which nothing can do more than calculate.

use std::{collections::BTreeSet, future::Future};

use super::{
    dialect::{MySqlDialect, RULES, WORDS_BEFORE_PARENTHESIS, Words, names, unquoted},
    functions, packets, place,
    run::MySqlConnection,
    stream::{self, CLOSE, Channel, PREPARE},
};
use crate::{
    Dialect as _, QueryError,
    dialect::{TokenKind, tokens},
};

type Rows = Vec<Vec<Option<String>>>;

/// Runs small statements of our own. `None` if one fails.
pub(super) trait Asks {
    fn rows(&mut self, sql: &str) -> impl Future<Output = Option<Rows>> + Send;
}

pub(super) struct OfChannel<'a> {
    pub channel: &'a mut Channel,
    pub old_ends: bool,
}

impl Asks for OfChannel<'_> {
    async fn rows(&mut self, sql: &str) -> Option<Rows> {
        stream::query(self.channel, sql, self.old_ends).await.ok()
    }
}

impl Asks for MySqlConnection {
    async fn rows(&mut self, sql: &str) -> Option<Rows> {
        self.ask(sql).await.ok()
    }
}

fn list(names: &BTreeSet<String>) -> String {
    let quoted: Vec<_> = names
        .iter()
        .map(|name| MySqlDialect.quote_literal(name))
        .collect();
    quoted.join(",")
}

/// Whether nothing that a statement reads can write. Its own text was checked
/// before, but it can read views, and these can call functions. `schema` is
/// where names without one are looked up.
pub(super) async fn views_only_read(
    server: &mut impl Asks,
    statement: &str,
    schema: Option<String>,
) -> Option<bool> {
    let mut schemas: BTreeSet<String> = schema.into_iter().collect();
    let mut seen = BTreeSet::new();
    let mut to_check = names(statement);
    while !to_check.is_empty() {
        schemas.extend(to_check.iter().cloned());
        let sql = format!(
            "select view_definition from information_schema.views \
             where table_schema in ({}) and table_name in ({})",
            list(&schemas),
            list(&to_check),
        );
        let rows = server.rows(&sql).await?;
        seen.append(&mut to_check);
        for definition in rows.into_iter().flatten() {
            // Without the right to see it, it is empty.
            let definition = definition.filter(|definition| !definition.is_empty())?;
            if !MySqlDialect.only_reads(&definition) {
                return Some(false);
            }
            to_check.extend(names(&definition));
        }
        to_check.retain(|name| !seen.contains(name));
    }
    Some(true)
}

/// The names in a statement that could be functions we don't know, so nobody
/// may have made them yet. `None` if the statement can't be prepared.
fn unknown_calls(statement: &str) -> Option<BTreeSet<String>> {
    let words = Words::of(statement);
    let (is_insert, can_prepare) = match words.at(0) {
        "insert" | "replace" => (true, true),
        "select" | "update" | "delete" | "with" | "values" | "table" => (false, true),
        _ => (false, false),
    };
    if !can_prepare || words.runs_comments || words.assigns {
        return None;
    }
    // These write files and variables, and sequences count.
    let targets = (0..words.len()).filter(|&ix| words.at(ix) == "into");
    let modifiers = ["low_priority", "high_priority", "delayed", "ignore"];
    for ix in targets {
        let is_first = is_insert && (1..ix).all(|ix| modifiers.contains(&words.at(ix)));
        if !is_first {
            return None;
        }
    }
    if words.has_sequence(&["next", "value"]) || words.has_sequence(&["previous", "value"]) {
        return None;
    }
    let tokens: Vec<_> = tokens(statement, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .collect();
    let text = |ix: usize| &statement[tokens[ix].range.clone()];
    let mut unknown = BTreeSet::new();
    for ix in (1..tokens.len()).filter(|&ix| text(ix) == "(") {
        let before = &tokens[ix - 1];
        let is_word = match before.kind {
            TokenKind::Word => true,
            TokenKind::QuotedIdentifier => false,
            _ => continue,
        };
        let is_qualified = ix > 1 && text(ix - 2) == ".";
        if !is_word || is_qualified {
            unknown.insert(unquoted(text(ix - 1)));
            continue;
        }
        let name = text(ix - 1).to_ascii_lowercase();
        let is_type = ix > 1 && text(ix - 2).eq_ignore_ascii_case("as");
        let is_harmless = functions::is_harmless(&name);
        if !is_harmless && functions::is_built_in(&name) {
            return None;
        }
        // With a space, `count (a)` can call a stored function.
        let is_joined = before.range.end == tokens[ix].range.start;
        if !(is_type
            || WORDS_BEFORE_PARENTHESIS.contains(&name.as_str())
            || (is_harmless && is_joined))
        {
            unknown.insert(name);
        }
    }
    Some(unknown)
}

impl MySqlConnection {
    pub(super) async fn read_only_statement(
        &mut self,
        statement: &str,
    ) -> Option<Result<(), QueryError>> {
        let calls = unknown_calls(statement)?;
        if !calls.is_empty() {
            // Most of them are tables and the like. What is a function after
            // all would run.
            let list = list(&calls);
            let sql = format!(
                "select 1 from information_schema.routines \
                 where routine_type = 'FUNCTION' and routine_name in ({list}) limit 1"
            );
            if !self.rows(&sql).await?.is_empty() {
                return None;
            }
            let table = match self.is_maria() {
                true => "select 1 from mysql.func where name",
                false => "select 1 from performance_schema.user_defined_functions where udf_name",
            };
            let sql = format!("{table} in ({list}) limit 1");
            if !self.rows(&sql).await?.is_empty() {
                return None;
            }
        }
        let schema = self.rows("select database()").await?;
        let schema = schema.into_iter().flatten().flatten().next();
        if !views_only_read(self, statement, schema).await? {
            return None;
        }
        self.prepare(statement).await.ok()
    }

    /// The outer error is about the connection.
    async fn prepare(&mut self, statement: &str) -> Result<Result<(), QueryError>, QueryError> {
        self.send(PREPARE, statement).await?;
        let packet = self.receive().await?;
        if packets::is_error(&packet) {
            let mut error = packets::error(&packet);
            error.offset = place::find(&error, statement);
            return Ok(Err(error));
        }
        // A zero, the number of the statement, and how much is described below.
        let mut fields = packets::Fields(packet.get(1..).unwrap_or_default());
        let parts = (fields.number(4), fields.number(2), fields.number(2));
        let (Some(id), Some(columns), Some(parameters)) = parts else {
            return Err(self.confused());
        };
        for count in [parameters, columns] {
            if count > 0 {
                for _ in 0..count + u64::from(self.has_old_ends()) {
                    self.receive().await?;
                }
            }
        }
        // There is no answer to this one.
        self.send_bytes(CLOSE, &(id as u32).to_le_bytes()).await?;
        Ok(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_what_can_be_prepared() {
        let unknown = |sql: &str| {
            let calls = unknown_calls(sql).unwrap_or_else(|| panic!("{sql}"));
            calls.into_iter().collect::<Vec<_>>().join(" ")
        };
        for (sql, calls) in [
            ("select round(a), Count(*) from t where a in (1)", ""),
            ("(select 1) union (select 2)", ""),
            (
                "insert into t (a) values (?) on duplicate key update a = values(a)",
                "t",
            ),
            ("insert ignore into `T` (a) select 1", "T"),
            ("replace low_priority into s.t (a) values (1)", "t"),
            ("with c (n) as (select 1) select total(n) from c", "c total"),
            (
                "select shop.total(1), `total 2` (1), count (*)",
                "count total total 2",
            ),
            ("update t set a = cast(b as decimal(5, 2))", ""),
        ] {
            assert_eq!(unknown(sql), calls, "{sql}");
        }
        for sql in [
            "",
            "call p()",
            "set @a = 1",
            "create table t (a int)",
            "explain select 1",
            "do sleep(1)",
            "select sleep(1)",
            "select SLEEP (1)",
            "select a into @a from t",
            "select a into outfile '/tmp/a' from t",
            "insert into t select 1 into @a",
            "select @a := 1",
            "select last_insert_id(5)",
            "select next value for s",
            "select /*!80000 sleep(1), */ 1",
            "select /*M! sleep(1), */ 1",
        ] {
            assert_eq!(unknown_calls(sql), None, "{sql}");
        }
    }
}
