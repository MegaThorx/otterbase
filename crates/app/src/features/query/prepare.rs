//! What happens to a text before it is sent. Runs on another thread.

use std::ops::Range;

use gpui_kit::SharedString;
use otterbase_core::{
    Dialect,
    dialect::{redact, statement_at},
    sql::{
        analysis::{Analysis, ScopeId, ScopeKind, SourceKind, analyze},
        params::{Filled, Value},
    },
};
use serde::{Deserialize, Serialize};

use super::outcome::{Prepared, PreparedStatement, one_line};

/// Which part of the text to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum What {
    /// The selection, or the statement at the cursor.
    Statement,
    /// The selection, or everything.
    Selection,
    /// Everything, whatever is selected.
    All,
}

/// Finds the text to run, as a range of the whole. `None` if it is empty.
pub fn choose(
    text: &str,
    selection: Range<usize>,
    cursor: usize,
    what: What,
    dialect: &dyn Dialect,
) -> Option<Range<usize>> {
    let range = match what {
        What::Statement | What::Selection if !selection.is_empty() => selection,
        What::Statement => statement_at(&dialect.split(text), cursor)?.range.clone(),
        What::Selection | What::All => 0..text.len(),
    };
    // Comments alone aren't worth sending.
    let has_statement = !dialect.split(&text[range.clone()]).is_empty();
    has_statement.then_some(range)
}

pub fn prepare(
    filled: Filled,
    source: Option<(SharedString, usize)>,
    dialect: &dyn Dialect,
) -> Prepared {
    let sql = &filled.sql;
    let statements = dialect.split(sql).into_iter().map(|statement| {
        let body = &sql[statement.body.clone()];
        PreparedStatement {
            title: title(body, dialect).into(),
            changes_text: changes_text(body),
            range: statement.range,
        }
    });
    Prepared {
        statements: statements.collect(),
        sets_path: sets_path(sql),
        source,
        filled,
    }
}

/// Whether a value stands where the log hides it, such as after `password`.
/// It then isn't remembered, whatever its parameter is called.
pub fn is_password(value: &Value, filled: &str, dialect: &dyn Dialect) -> bool {
    let Ok(value) = value.sql(dialect) else {
        return false;
    };
    let redacted = redact(filled, dialect.lex_rules());
    let count = |text: &str| text.matches(value.as_str()).count();
    count(&redacted) < count(filled)
}

/// Also true for a new role or schema, which can be part of the path.
fn sets_path(sql: &str) -> bool {
    let start: String = sql.chars().take(10_000).collect();
    let start = start.to_lowercase();
    let words = ["search_path", "set role", "reset", "discard", "schema"];
    // MySQL switches with `use name`.
    words.iter().any(|word| start.contains(word)) || start.split_whitespace().any(|w| w == "use")
}

/// Whether the session may write values differently afterwards, such as dates.
/// These are the settings of [`Dialect::text_settings`].
fn changes_text(statement: &str) -> bool {
    let start: String = statement.chars().take(10_000).collect();
    let start = start.to_lowercase();
    let first = start.split_whitespace().next().unwrap_or_default();
    let names = [
        "datestyle",
        "timezone",
        "time zone",
        "intervalstyle",
        "bytea_output",
        "extra_float_digits",
        "lc_monetary",
        "xml",
        "all",
    ];
    (["set", "reset", "discard"].contains(&first) || start.contains("set_config"))
        && names.iter().any(|name| start.contains(name))
}

/// The table a statement is about, or how it starts.
fn title(statement: &str, dialect: &dyn Dialect) -> String {
    // The table stands near the start, and scripts can be long.
    let mut end = statement.len().min(20_000);
    while !statement.is_char_boundary(end) {
        end -= 1;
    }
    let analysis = analyze(statement, 0..end, dialect);
    match first_table(&analysis) {
        Some(name) => name,
        None => one_line(statement).chars().take(24).collect(),
    }
}

fn first_table(analysis: &Analysis) -> Option<String> {
    let mut id = ScopeId(0);
    loop {
        let scope = analysis.scopes.get(id.0)?;
        if scope.kind == ScopeKind::With {
            let is_cte = |id| scope.ctes.iter().any(|cte| cte.scope == Some(id));
            let mut after = (id.0 + 1..analysis.scopes.len()).map(ScopeId);
            id = after.find(|next| analysis.scope(*next).parent == Some(id) && !is_cte(*next))?;
            continue;
        }
        match &scope.sources.first()?.kind {
            SourceKind::Table(path) | SourceKind::Function(path) => {
                return Some(path.last()?.text.clone());
            }
            SourceKind::Subquery(inner) => id = *inner,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use otterbase_core::driver;

    fn dialect() -> &'static dyn Dialect {
        driver::by_id("postgres").unwrap().dialect()
    }

    #[test]
    fn chooses_what_to_run() {
        let text = "select 1;\n-- note\nselect 'é;';  \n\n-- end";
        let chosen = |selection: Range<usize>, cursor, what| {
            choose(text, selection, cursor, what, dialect()).map(|range| &text[range])
        };
        assert_eq!(chosen(0..0, 0, What::Statement), Some("select 1"));
        assert_eq!(chosen(9..9, 9, What::Statement), Some("select 1"));
        assert_eq!(
            chosen(0..0, 12, What::Statement),
            Some("-- note\nselect 'é;'")
        );
        assert_eq!(
            chosen(0..0, text.len(), What::Statement),
            Some("-- note\nselect 'é;'")
        );
        assert_eq!(chosen(7..8, 8, What::Statement), Some("1"));
        assert_eq!(chosen(7..8, 8, What::All), Some(text));
        assert_eq!(chosen(0..0, 0, What::Selection), Some(text));
        assert_eq!(chosen(10..17, 17, What::Selection), None);
    }

    #[test]
    fn knows_what_changes_how_values_are_written() {
        assert!(changes_text("SET LOCAL DateStyle = 'German'"));
        assert!(changes_text("reset all"));
        assert!(changes_text("select set_config('TimeZone', 'UTC', false)"));
        assert!(!changes_text("set search_path to a"));
        assert!(!changes_text("update t set timezone = 'UTC'"));
    }

    #[test]
    fn passwords_are_not_remembered() {
        let secret = |value: &str, sql| is_password(&Value::Text(value.into()), sql, dialect());
        assert!(secret("x", "alter role a password 'x'"));
        assert!(!secret("x", "select 'x'"));
        assert!(!secret("a", "alter role a password 'x'"));
    }

    #[test]
    fn titles_name_the_table() {
        let title = |sql| title(sql, dialect());
        assert_eq!(title("select * from a.orders o join x on true"), "orders");
        assert_eq!(title("select * from a.orders"), "orders");
        assert_eq!(title("with a as (select 1 from t) select * from b"), "b");
        assert_eq!(title("select * from (select * from c) x"), "c");
        assert_eq!(title("show search_path"), "show search_path");
        assert_eq!(title("select 1,\n  2"), "select 1, 2");
        assert_eq!(
            title("insert into orders (id) select 1 returning id"),
            "orders"
        );
    }
}
