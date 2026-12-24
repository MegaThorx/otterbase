//! What could be typed at a place in a text.
//!
//! [`complete`] combines [`analyze`] with a catalog. It takes a few
//! milliseconds for large catalogs, so call it on another thread.

mod context;
mod items;
mod phrases;
#[cfg(test)]
mod tests;

use std::ops::Range;

use super::{analysis::Resolver, format::KeywordCase, fuzzy::fuzzy};
use crate::{
    catalog::Catalog,
    dialect::{Dialect, TokenKind, tokens},
};
use context::Place;

/// More than anybody reads.
const MAX_ITEMS: usize = 100;

pub struct Request<'a> {
    pub sql: &'a str,
    /// The cursor.
    pub offset: usize,
    pub dialect: &'a dyn Dialect,
    pub catalog: &'a Catalog,
    /// The schemas whose objects need no schema before their name.
    pub search_path: &'a [String],
    /// [`KeywordCase::Keep`] goes by what was typed.
    pub keywords: KeywordCase,
    /// Give tables in `from` an alias.
    pub aliases: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Completions {
    /// What an item replaces.
    pub range: Range<usize>,
    /// The best comes first.
    pub items: Vec<Item>,
    /// Statements start here, so that whole snippets fit.
    pub at_start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub kind: ItemKind,
    /// What it is called in the list.
    pub label: String,
    /// Which bytes of the label match what was typed.
    pub matched: Vec<usize>,
    /// The type of a column, the arguments of a function, and so on.
    pub detail: String,
    /// The comment in the database.
    pub comment: Option<String>,
    pub insert: String,
    /// Where the cursor goes, if not behind the text.
    pub cursor: Option<usize>,
    score: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    Keyword,
    Schema,
    Table,
    View,
    /// A `with` query.
    Cte,
    /// A table of the query, by the name it has there.
    Alias,
    Column,
    Function,
    Type,
    /// The condition of a join, or a table with it.
    Join,
    /// Several columns at once.
    Columns,
}

pub fn complete(request: &Request) -> Completions {
    let offset = request.offset;
    if let Some(body) = body_at(request) {
        let start = body.start + statement_in(&request.sql[body.start..offset], request.dialect);
        let mut found = complete(&Request {
            sql: &request.sql[start..body.end],
            offset: offset - start,
            ..*request
        });
        found.range = found.range.start + start..found.range.end + start;
        return found;
    }
    let statements = request.dialect.split(request.sql);
    let ended = statements.iter().rfind(|statement| {
        // Without a semicolon, only white space can be behind it.
        let mark = &request.sql[statement.range.end..statement.end];
        statement.end <= offset && !mark.trim().is_empty()
    });
    let from = ended.map_or(0, |statement| statement.end);
    let to = statements
        .iter()
        .find(|statement| statement.end >= offset && statement.end > from)
        .map_or(request.sql.len(), |statement| statement.end);
    let mut found = complete_statement(&Request {
        sql: &request.sql[from..to],
        offset: offset - from,
        ..*request
    });
    found.range = found.range.start + from..found.range.end + from;
    found
}

/// The text between `$$` and `$$` if the cursor is in there, as the body of a
/// routine is SQL as well.
fn body_at(request: &Request) -> Option<Range<usize>> {
    let (sql, offset) = (request.sql, request.offset);
    // Most texts have none.
    if !sql[..offset].contains('$') {
        return None;
    }
    let mut first = None;
    let mut found = None;
    for token in tokens(sql, request.dialect.lex_rules()) {
        if token.range.end >= offset {
            found = Some(token);
            break;
        }
        match token.kind {
            TokenKind::Semicolon => first = None,
            TokenKind::Comment => {}
            _ => first = first.or(Some(token.range)),
        }
    }
    let (token, first) = (found?, &sql[first?]);
    if !["create", "do"]
        .iter()
        .any(|word| first.eq_ignore_ascii_case(word))
    {
        return None;
    }
    let text = &sql[token.range.clone()];
    if token.kind != TokenKind::String || !text.starts_with('$') {
        return None;
    }
    let tag = text[1..].find('$')? + 2;
    let start = token.range.start + tag;
    let end = match token.finished {
        true => token.range.end - tag,
        false => token.range.end,
    };
    (start <= offset && offset <= end).then_some(start..end)
}

/// Where the last statement starts, behind words of a procedural language
/// that no `;` separates from it.
fn statement_in(body: &str, dialect: &dyn Dialect) -> usize {
    let is = |word: &str, all: &[&str]| all.iter().any(|one| word.eq_ignore_ascii_case(one));
    let mut start = 0;
    let mut before = "";
    for token in tokens(body, dialect.lex_rules()) {
        let word = &body[token.range.clone()];
        let starts = is(
            word,
            &["select", "insert", "update", "delete", "with", "perform"],
        );
        if token.kind == TokenKind::Semicolon {
            start = token.range.end;
        } else if is(before, &["begin", "loop", "declare"])
            || starts && is(before, &["then", "else", "query", "in", "for"])
        {
            start = token.range.start;
        }
        before = word;
    }
    match is(before, &["begin", "loop", "declare"]) {
        // Nothing follows yet.
        true => body.len(),
        false => start,
    }
}

fn complete_statement(request: &Request) -> Completions {
    let Some(place) = Place::find(request) else {
        return Completions {
            range: request.offset..request.offset,
            ..Completions::default()
        };
    };
    let mut found = Found {
        request,
        place: &place,
        resolver: Resolver {
            analysis: &place.analysis,
            catalog: request.catalog,
            search_path: request.search_path,
        },
        items: Vec::new(),
        floor: i32::MIN,
    };
    found.collect();
    let mut items = found.items;
    let better = |a: &Item, b: &Item| {
        (b.score.cmp(&a.score))
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.detail.cmp(&b.detail))
    };
    items.sort_by(better);
    items.dedup_by(|a, b| a.kind == b.kind && a.insert == b.insert && a.detail == b.detail);
    items.truncate(MAX_ITEMS);
    Completions {
        range: place.replace.clone(),
        items,
        at_start: place.is_start(),
    }
}

struct Found<'a> {
    request: &'a Request<'a>,
    place: &'a Place,
    resolver: Resolver<'a>,
    items: Vec<Item>,
    /// Anything worse has no chance to be shown.
    floor: i32,
}

/// An item before it is known whether it matches.
struct Candidate<'a> {
    kind: ItemKind,
    /// What is compared with the typed text.
    name: &'a str,
    /// Counts on top of how well the name matches.
    weight: i32,
}

impl Found<'_> {
    /// Adds an item if its name matches well enough. `fill` only runs in that
    /// case, and should do whatever takes time.
    fn add(&mut self, candidate: &Candidate, fill: impl FnOnce(&Self, &mut Item)) {
        let Some(matched) = fuzzy(&self.place.typed, candidate.name) else {
            return;
        };
        let score = matched.score + candidate.weight;
        if score <= self.floor {
            return;
        }
        let mut item = Item {
            kind: candidate.kind,
            label: candidate.name.to_owned(),
            matched: matched.positions,
            detail: String::new(),
            comment: None,
            insert: String::new(),
            cursor: None,
            score,
        };
        fill(self, &mut item);
        if item.insert.is_empty() {
            item.insert.clone_from(&item.label);
        }
        self.items.push(item);
        if self.items.len() >= MAX_ITEMS * 8 {
            // More than are shown, as some are the same as others.
            let keep = MAX_ITEMS * 2;
            // Objects come by name, so among equals the first ones stay.
            self.items.sort_by_key(|item| std::cmp::Reverse(item.score));
            self.items.truncate(keep);
            let worst = self.items.last().map(|item| item.score);
            self.floor = worst.unwrap_or(i32::MIN);
        }
    }

    /// The name as it has to be written. Only quotes it if it must be, or if
    /// a quote was typed already.
    fn quoted(&self, name: &str) -> String {
        let dialect = self.request.dialect;
        let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && dialect.fold(name) == name
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && !name.is_empty()
            && !dialect.keyword(name).is_some_and(|word| word.reserved);
        match plain && !self.place.quoted {
            true => name.to_owned(),
            false => dialect.quote_identifier(name),
        }
    }
}
