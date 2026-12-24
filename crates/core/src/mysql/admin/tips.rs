//! What could make a plan faster. As for Postgres, every tip needs clear
//! numbers behind it.

use super::{
    super::dialect::{RULES, unquoted},
    identifier, qualified,
};
use crate::{
    admin::{
        Misjudged, Plan, PlanFacts, PlanNode, TableFacts, Tip, TipKind,
        advice::{Key, MANY_ROWS, conjuncts, count, in_order, percent, unwrap},
    },
    dialect::{TokenKind, tokens},
};

/// An index pays if no more than this share of the rows is wanted. MySQL
/// guesses a tenth for everything it knows nothing about.
const FEW: f64 = 0.11;

pub fn tips(plan: &Plan, facts: &PlanFacts) -> Vec<Tip> {
    let mut tips: Vec<Tip> = Vec::new();
    for ix in 0..plan.nodes.len() {
        let Some(read) = Read::new(plan, ix, facts) else {
            tips.extend(merges(plan, ix, facts));
            continue;
        };
        let found = read.missing_index().or_else(|| read.wasted_rows());
        for tip in found.into_iter().chain(read.wrong_estimate()) {
            let is_known = |other: &Tip| tip.sql.is_some() && other.sql == tip.sql;
            if !tips.iter().any(is_known) {
                tips.push(tip);
            }
        }
    }
    // The most expensive steps first.
    tips.sort_by(|a, b| {
        let share = |tip: &Tip| plan.share(tip.node);
        a.kind.cmp(&b.kind).then(share(b).total_cmp(&share(a)))
    });
    tips
}

/// A step that reads a table and keeps some of its rows. MySQL has a step of
/// its own for the condition.
struct Read<'a> {
    ix: usize,
    is_maria: bool,
    scan: &'a PlanNode,
    table: &'a TableFacts,
    alias: &'a str,
    condition: &'a str,
    /// Of the whole time or cost, together with the condition.
    share: f64,
    /// In all loops.
    read: f64,
    kept: f64,
    expected: f64,
    loops: f64,
    is_measured: bool,
}

impl<'a> Read<'a> {
    fn new(plan: &'a Plan, ix: usize, facts: &'a PlanFacts) -> Option<Self> {
        let scan = &plan.nodes[ix];
        let alias = scan.alias.as_deref().or(scan.target.as_deref())?;
        let table = facts.aliased(alias)?;
        let filter = match scan.filter {
            Some(_) => scan,
            None => &plan.nodes[scan.parent?],
        };
        let is_own = std::ptr::eq(filter, scan);
        if !is_own && filter.kind != "Filter" {
            return None;
        }
        let condition = filter.filter.as_deref()?;
        let share = match (is_own, scan.parent) {
            (false, Some(parent)) => plan.share(ix) + plan.share(parent),
            _ => plan.share(ix),
        };
        let loops = scan.actual.map_or(1., |actual| actual.loops);
        if loops == 0. {
            return None;
        }
        let kept = match filter.actual {
            Some(actual) => actual.total_rows(),
            None => filter.estimated_rows,
        };
        let read = match (is_own, scan.actual) {
            (true, Some(_)) => kept + scan.removed_rows?,
            // The plan only has what is left.
            (true, None) => table.rows?,
            (false, Some(actual)) => actual.total_rows(),
            (false, None) => scan.estimated_rows,
        };
        Some(Self {
            ix,
            is_maria: is_own,
            scan,
            table,
            alias,
            condition,
            share,
            read,
            kept,
            expected: filter.estimated_rows * loops,
            loops,
            is_measured: scan.actual.is_some(),
        })
    }

    fn keys(&self) -> Vec<Key> {
        index_columns(self.condition, self.alias, &self.table.columns)
    }

    fn is_whole(&self) -> bool {
        matches!(self.scan.kind.as_str(), "Table scan" | "Index scan")
    }

    fn missing_index(&self) -> Option<Tip> {
        let is_worth_it = self.read >= MANY_ROWS && self.kept <= self.read * FEW;
        if !self.is_whole() || !is_worth_it || self.share < 0.1 {
            return None;
        }
        let columns = in_order(self.keys())?;
        // The server knows this index and had a reason not to use it.
        if self
            .table
            .indexes
            .iter()
            .any(|index| index.first() == columns.first())
        {
            return None;
        }
        let list = columns.join(", ");
        let measured = match self.is_measured {
            true if self.kept < 1. => {
                format!("{} rows are read and none is needed.", count(self.read))
            }
            true => format!(
                "{} rows are read and only {} of them ({}) are needed.",
                count(self.read),
                count(self.kept),
                percent(self.kept / self.read)
            ),
            false => format!(
                "The whole table is read, about {} rows, for an expected {} of them.",
                count(self.read),
                count(self.kept)
            ),
        };
        let again = match self.loops {
            ..2. => String::new(),
            loops => format!(" It is read {} times.", count(loops)),
        };
        let name: String = columns.join("_").chars().take(60).collect();
        let quoted: Vec<_> = columns.iter().map(|column| identifier(column)).collect();
        Some(Tip {
            kind: TipKind::MissingIndex,
            node: self.ix,
            title: format!("Index {} on {list}", self.table.name),
            why: format!(
                "{measured}{again} With an index on {list}, the condition {} finds them \
                 directly. Every write to the table then takes a little longer.",
                self.condition
            ),
            sql: Some(format!(
                "create index {} on {} ({});",
                identifier(&name),
                self.name(),
                quoted.join(", ")
            )),
        })
    }

    fn name(&self) -> String {
        qualified(&self.table.name.schema, &self.table.name.name)
    }

    fn wasted_rows(&self) -> Option<Tip> {
        let removed = self.read - self.kept;
        let is_bad = removed >= MANY_ROWS * 5. && self.kept <= self.read * 0.05;
        // An index that is there and isn't used has another reason.
        let could_help = !self.keys().is_empty();
        if !self.is_measured || !is_bad || self.share < 0.2 || could_help {
            return None;
        }
        Some(Tip {
            kind: TipKind::WastedRows,
            node: self.ix,
            title: format!(
                "{} throws away {} of its rows",
                self.scan.title(),
                percent(removed / self.read)
            ),
            why: format!(
                "{} rows are read and {} of them don't fit {}. No plain index fits this \
                 condition. Consider an index on a generated column that holds the expression, or \
                 a full-text index for searches inside a text.",
                count(self.read),
                count(removed),
                self.condition
            ),
            sql: None,
        })
    }

    /// Without a histogram, the servers can only guess how many rows fit a
    /// condition on columns that have no index.
    fn wrong_estimate(&self) -> Option<Tip> {
        const WRONG: f64 = 10.;
        if !self.is_measured || self.table.is_analyzed || !self.is_whole() {
            return None;
        }
        let (came, expected) = (self.kept.max(1.), self.expected.max(1.));
        let misjudged = match came >= expected {
            true => Misjudged::More(came / expected),
            false => Misjudged::Fewer(expected / came),
        };
        if misjudged.factor() < WRONG || (came - expected).abs() < 1_000. {
            return None;
        }
        let mut columns: Vec<String> = Vec::new();
        for key in self.keys() {
            let is_indexed = self
                .table
                .indexes
                .iter()
                .any(|it| it.first() == Some(&key.name));
            if !is_indexed && !columns.contains(&key.name) {
                columns.push(key.name);
            }
        }
        if columns.is_empty() {
            return None;
        }
        let quoted: Vec<_> = columns.iter().map(|column| identifier(column)).collect();
        let (quoted, name) = (quoted.join(", "), self.name());
        let factor = match misjudged {
            Misjudged::More(factor) => format!("{} times more", count(factor)),
            Misjudged::Fewer(factor) => format!("{} times fewer", count(factor)),
        };
        Some(Tip {
            kind: TipKind::WrongEstimate,
            node: self.ix,
            title: format!("{}: {factor} rows than expected", self.scan.title()),
            why: format!(
                "The server expected {} rows and got {}. Wrong numbers lead to the wrong order or \
                 kind of join. It knows nothing about the values of {}. With a histogram it does.",
                count(expected),
                count(self.kept),
                columns.join(", ")
            ),
            sql: Some(match self.is_maria {
                true => {
                    format!("analyze table {name} persistent for columns ({quoted}) indexes ();")
                }
                false => format!("analyze table {name} update histogram on {quoted};"),
            }),
        })
    }
}

/// A sort that had to use files.
fn merges(plan: &Plan, ix: usize, facts: &PlanFacts) -> Option<Tip> {
    const MB: f64 = 1024. * 1024.;
    let node = &plan.nodes[ix];
    let needed = node.needed_memory?;
    if plan.share(ix) < 0.1 {
        return None;
    }
    let megabytes = 2_f64.powf((needed / MB).max(1.).log2().ceil());
    let now = match facts.work_memory {
        Some(bytes) => format!(" It may use {:.1} MB (sort_buffer_size).", bytes / MB),
        None => String::new(),
    };
    let (advice, sql) = match megabytes <= 256. {
        true => (
            format!(
                "About {megabytes:.0} MB would be enough. Set it only for the session that needs \
                 it: every sort of every connection may take as much."
            ),
            Some(format!(
                "set session sort_buffer_size = {:.0};",
                megabytes * MB
            )),
        ),
        false => (
            "It would take more than 256 MB to avoid this. Reading fewer rows or columns, or an \
             index that already has the right order, helps more."
                .to_owned(),
            None,
        ),
    };
    Some(Tip {
        kind: TipKind::Spill,
        node: ix,
        title: format!("{} doesn't fit into memory", node.title()),
        why: format!("Its parts were merged in files.{now} {advice}"),
        sql,
    })
}

/// Finds comparisons in a condition that an index on the table called `alias`
/// could answer. `OR` makes that impossible, so there are none then.
fn index_columns(condition: &str, alias: &str, columns: &[String]) -> Vec<Key> {
    // Marks a value that is computed only once.
    let condition = condition.replace("<cache>", "");
    let mut words: Vec<&str> = tokens(&condition, &RULES)
        .filter(|token| token.kind != TokenKind::Comment)
        .map(|token| &condition[token.range])
        .collect();
    // This `and` doesn't separate two conditions.
    let mut in_between = false;
    for word in &mut words {
        if word.eq_ignore_ascii_case("between") {
            in_between = true;
        } else if in_between && word.eq_ignore_ascii_case("and") {
            (*word, in_between) = (",", false);
        }
    }
    let mut keys = Vec::new();
    for part in conjuncts(&words).unwrap_or_default() {
        if let Some(key) = comparison(part, alias, columns)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

fn comparison(words: &[&str], alias: &str, columns: &[String]) -> Option<Key> {
    let words = unwrap(words);
    let is_symbol = |word: &str| !word.is_empty() && word.chars().all(|c| "=<>!".contains(c));
    let mut depth = 0;
    let at = words.iter().position(|word| {
        match *word {
            "(" => depth += 1,
            ")" => depth -= 1,
            _ => {}
        }
        let is_word = ["in", "between", "like"]
            .iter()
            .any(|other| word.eq_ignore_ascii_case(other));
        depth == 0 && (is_symbol(word) || is_word)
    })?;
    let length = words[at..]
        .iter()
        .take_while(|word| is_symbol(word))
        .count();
    let (left, right) = (&words[..at], &words[at + length.max(1)..]);
    let is_range = match (words[at..at + length].concat().as_str(), words[at]) {
        ("=" | "<=>", _) => false,
        ("<" | ">" | "<=" | ">=", _) => true,
        ("", word) if word.eq_ignore_ascii_case("in") => false,
        ("", word) if word.eq_ignore_ascii_case("between") => true,
        ("", _) => match right {
            [text] if text.starts_with('\'') && !text.starts_with(['%', '_']) => {
                if text[1..].starts_with(['%', '_']) {
                    return None;
                }
                true
            }
            _ => return None,
        },
        _ => return None,
    };
    let is_plain = length > 0;
    let (name, other) = match column(left, alias, columns) {
        Some(name) => (name, right),
        None if is_plain => (column(right, alias, columns)?, left),
        None => return None,
    };
    // Comparing two columns of the same row needs all rows.
    let is_own = other
        .windows(2)
        .any(|words| words[1] == "." && unquoted(words[0]) == alias);
    (!is_own).then_some(Key { name, is_range })
}

/// `total`, `o.total`, or `shop.o.total`, each part perhaps in quotes.
fn column(words: &[&str], alias: &str, columns: &[String]) -> Option<String> {
    let (table, column) = match unwrap(words) {
        [column] => (None, column),
        [table, ".", column] | [_, ".", table, ".", column] => (Some(table), column),
        _ => return None,
    };
    if table.is_some_and(|table| unquoted(table) != alias) {
        return None;
    }
    let column = unquoted(column);
    let mut all = columns.iter();
    all.find(|other| other.eq_ignore_ascii_case(&column))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(condition: &str) -> Vec<(String, bool)> {
        let columns = ["a", "b", "Odd Name"].map(str::to_owned);
        index_columns(condition, "t", &columns)
            .into_iter()
            .map(|key| (key.name, key.is_range))
            .collect()
    }

    #[test]
    fn reads_conditions() {
        let key = |name: &str, is_range| (name.to_owned(), is_range);
        assert_eq!(found("(t.a = 5.00)"), [key("a", false)]);
        assert_eq!(
            found("(`shop`.`t`.`Odd Name` <=> 1)"),
            [key("Odd Name", false)]
        );
        assert_eq!(found("(5 < t.a)"), [key("a", true)]);
        assert_eq!(
            found("t.a between <cache>('1') and <cache>('2') and t.b in (1,2)"),
            [key("a", true), key("b", false)]
        );
        assert_eq!(found("(t.b = o.a)"), [key("b", false)]);
        assert_eq!(found("t.b like 'a%'"), [key("b", true)]);
        for none in [
            "t.b like '%a'",
            "((t.a = 1) or (t.b = 2))",
            "(t.a <> 1)",
            "(upper(t.a) = 'B')",
            "((t.a + 1) = 5)",
            "(t.a = t.b)",
            "(t.a not in (1,2))",
            "(o.a = 1)",
            "<in_optimizer>(t.a,t.a in (select #4) is false)",
            "",
        ] {
            assert!(found(none).is_empty(), "{none}: {:?}", found(none));
        }
    }
}
