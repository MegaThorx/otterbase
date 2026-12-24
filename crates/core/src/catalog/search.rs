//! Finds objects by a few letters of their name, fast enough to do it with
//! every key pressed.

use std::ops::Range;

use super::{Catalog, ObjectKind, ObjectName, ObjectRef};

/// Every name in a catalog, laid out for searching. Building one for a large
/// catalog takes some milliseconds, so do that away from the UI.
#[derive(Default)]
pub struct NameIndex {
    entries: Vec<Entry>,
    schemas: Vec<String>,
    /// All other names, one after the other.
    names: String,
}

struct Entry {
    kind: ObjectKind,
    /// `None` for what belongs to no schema.
    schema: Option<u32>,
    system: bool,
    /// The table that a part is in, otherwise empty.
    table: Range<u32>,
    name: Range<u32>,
    /// What tells routines with the same name apart.
    signature: Range<u32>,
    letters: u64,
}

/// What kinds of objects to look for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KindFilter {
    #[default]
    All,
    /// Tables, views, and the like.
    Relations,
    Columns,
    Routines,
    /// Everything else.
    Others,
}

impl KindFilter {
    pub fn matches(self, kind: ObjectKind) -> bool {
        let own = match kind {
            ObjectKind::Relation(_) => Self::Relations,
            ObjectKind::Column => Self::Columns,
            ObjectKind::Routine(_) => Self::Routines,
            _ => Self::Others,
        };
        self == Self::All || self == own
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub object: ObjectRef,
    /// Higher is better, also between several catalogs.
    pub score: i32,
    /// Bytes of [`ObjectRef::short_name`] that matched.
    pub matched: Vec<Range<usize>>,
}

/// What to look for: `cust`, `shop.cust`, or `cust mail`. The last word is
/// looked for in the name, those before it in the schema and table as well.
#[derive(Debug, Default, Clone)]
pub struct NameQuery {
    last: Vec<char>,
    letters: u64,
    before: Vec<Vec<char>>,
}

impl NameQuery {
    pub fn new(text: &str) -> Self {
        let words = text.split(|c: char| c.is_whitespace() || c == '.');
        let words = words.map(|word| {
            word.chars()
                .filter(|c| !matches!(c, '"' | '`'))
                .map(fold)
                .collect()
        });
        let mut words: Vec<Vec<char>> = words.filter(|word: &Vec<char>| !word.is_empty()).collect();
        let last = words.pop().unwrap_or_default();
        Self {
            letters: last.iter().fold(0, |letters, c| letters | letter(*c)),
            last,
            before: words,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.last.is_empty()
    }
}

fn fold(c: char) -> char {
    match c.is_ascii() {
        true => c.to_ascii_lowercase(),
        false => c.to_lowercase().next().unwrap_or(c),
    }
}

/// A bit for each letter and digit, to rule out most names at a glance.
fn letter(c: char) -> u64 {
    match c {
        'a'..='z' => 1 << (c as u32 - 'a' as u32),
        '0'..='9' => 1 << (c as u32 - '0' as u32 + 26),
        _ => 1 << (36 + c as u32 % 28),
    }
}

/// How well `word`, in lower case, fits `name`, and where. The letters have to
/// appear in order, best at the start of the name or of a word in it.
pub fn fuzzy(name: &str, word: &[char]) -> Option<(i32, Vec<Range<usize>>)> {
    if word.is_empty() {
        return Some((0, Vec::new()));
    }
    let chars: Vec<(usize, char)> = name.char_indices().collect();
    let folded: Vec<char> = chars.iter().map(|(_, c)| fold(*c)).collect();
    let starts_word = |ix: usize| {
        ix == 0 || {
            let (before, this) = (chars[ix - 1].1, chars[ix].1);
            !before.is_alphanumeric()
                || (before.is_lowercase() && this.is_uppercase())
                || (this.is_numeric() && !before.is_numeric())
        }
    };
    let span = |from: usize, to: usize| {
        chars[from].0..chars.get(to).map_or(name.len(), |(offset, _)| *offset)
    };
    // Shorter names are closer to what was typed.
    let length = i32::try_from(chars.len().min(64)).unwrap_or(64);
    let places = folded
        .len()
        .checked_sub(word.len())
        .map_or(0..0, |last| 0..last + 1);
    let mut places = places.filter(|ix| folded[*ix..].starts_with(word));
    if let Some(first) = places.next() {
        let place = match starts_word(first) {
            true => first,
            false => places.find(|ix| starts_word(*ix)).unwrap_or(first),
        };
        let score = match place {
            0 if folded.len() == word.len() => 1000,
            0 => 800,
            _ if starts_word(place) => 600,
            _ => 400,
        };
        return Some((score - length, vec![span(place, place + word.len())]));
    }
    // One letter after the other, preferring the starts of words.
    let scattered = |prefer_starts: bool| -> Option<Vec<usize>> {
        let mut found: Vec<usize> = Vec::with_capacity(word.len());
        for letter in word {
            let from = found.last().map_or(0, |last| last + 1);
            let mut rest = (from..folded.len()).filter(|ix| folded[*ix] == *letter);
            let next = rest.clone().next()?;
            let start = rest.find(|ix| starts_word(*ix));
            found.push(match start {
                Some(start) if prefer_starts && (next != from || from == 0) => start,
                _ => next,
            });
        }
        Some(found)
    };
    let found = scattered(true).or_else(|| scattered(false))?;
    let starts = found.iter().filter(|ix| starts_word(**ix)).count();
    let gaps = found
        .windows(2)
        .filter(|pair| pair[1] != pair[0] + 1)
        .count();
    let count = |number: usize| i32::try_from(number).unwrap_or(i32::MAX / 64);
    let score = 200 + 30 * count(starts) - 40 * count(gaps) - length;
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for ix in found {
        let range = span(ix, ix + 1);
        match ranges.last_mut() {
            Some(last) if last.end == range.start => last.end = range.end,
            _ => ranges.push(range),
        }
    }
    // Letters all over a long name are no match that anyone means.
    (score > 0).then_some((score, ranges))
}

impl NameIndex {
    pub fn new(catalog: &Catalog) -> Self {
        let mut index = Self::default();
        for schema in &catalog.schemas {
            let at = u32::try_from(index.schemas.len()).ok();
            index.schemas.push(schema.name.clone());
            let mut add = |kind, table: &str, name: &str, signature: &str| {
                index.add(kind, at, schema.system, [table, name, signature]);
            };
            add(ObjectKind::Schema, "", &schema.name, "");
            for relation in &schema.relations {
                let table = &relation.name;
                add(ObjectKind::Relation(relation.kind), "", table, "");
                for column in &relation.columns {
                    add(ObjectKind::Column, table, &column.name, "");
                }
                for constraint in &relation.constraints {
                    add(ObjectKind::Constraint, table, &constraint.name, "");
                }
                for key in &relation.foreign_keys {
                    add(ObjectKind::Constraint, table, &key.name, "");
                }
                for item in &relation.indexes {
                    add(ObjectKind::Index, table, &item.name, "");
                }
                for trigger in &relation.triggers {
                    add(ObjectKind::Trigger, table, &trigger.name, "");
                }
                for policy in &relation.policies {
                    add(ObjectKind::Policy, table, &policy.name, "");
                }
            }
            for routine in &schema.routines {
                let kind = ObjectKind::Routine(routine.kind);
                add(kind, "", &routine.name, &routine.signature);
            }
            for sequence in &schema.sequences {
                add(ObjectKind::Sequence, "", &sequence.name, "");
            }
            for event in &schema.events {
                add(ObjectKind::Event, "", &event.name, "");
            }
            for data_type in &schema.types {
                add(ObjectKind::Type(data_type.kind), "", &data_type.name, "");
            }
        }
        if let Some(server) = &catalog.server {
            let mut add = |kind, system, name: &str| index.add(kind, None, system, ["", name, ""]);
            for database in &server.databases {
                add(ObjectKind::Database, false, &database.name);
            }
            for extension in &server.extensions {
                add(ObjectKind::Extension, false, &extension.name);
            }
            for role in &server.roles {
                add(ObjectKind::Role, role.system, &role.name);
            }
            for server in &server.foreign_servers {
                add(ObjectKind::ForeignServer, false, &server.name);
            }
            for publication in &server.publications {
                add(ObjectKind::Publication, false, &publication.name);
            }
        }
        index
    }

    fn add(
        &mut self,
        kind: ObjectKind,
        schema: Option<u32>,
        system: bool,
        [table, name, signature]: [&str; 3],
    ) {
        let mut store = |text: &str| {
            // 4 GB of names would be another problem altogether.
            let start = self.names.len() as u32;
            self.names.push_str(text);
            start..self.names.len() as u32
        };
        let (table, own, signature) = (store(table), store(name), store(signature));
        self.entries.push(Entry {
            kind,
            schema,
            system,
            table,
            name: own,
            signature,
            letters: name.chars().fold(0, |all, c| all | letter(fold(c))),
        });
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The best matches, best first.
    pub fn search(&self, query: &NameQuery, kinds: KindFilter, limit: usize) -> Vec<Found> {
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let entries = self.entries.iter().enumerate();
        let found = entries.filter_map(|(ix, entry)| Some((self.score(entry, query, kinds)?, ix)));
        let mut found: Vec<(i32, usize)> = found.collect();
        let best_first = |a: &(i32, usize), b: &(i32, usize)| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
        if found.len() > limit {
            found.select_nth_unstable_by(limit - 1, best_first);
            found.truncate(limit);
        }
        found.sort_unstable_by(best_first);
        found
            .into_iter()
            .map(|(score, ix)| {
                let entry = &self.entries[ix];
                let name = self.text(&entry.name);
                Found {
                    object: self.object(entry),
                    score,
                    matched: fuzzy(name, &query.last).map_or(Vec::new(), |(_, matched)| matched),
                }
            })
            .collect()
    }

    fn score(&self, entry: &Entry, query: &NameQuery, kinds: KindFilter) -> Option<i32> {
        if entry.letters & query.letters != query.letters || !kinds.matches(entry.kind) {
            return None;
        }
        let (mut score, _) = fuzzy(self.text(&entry.name), &query.last)?;
        for word in &query.before {
            let schema = entry.schema.map(|ix| self.schemas[ix as usize].as_str());
            let table = self.text(&entry.table);
            let places = schema.into_iter().chain([table, self.text(&entry.name)]);
            let best = places
                .filter_map(|place| Some(fuzzy(place, word)?.0))
                .max()?;
            score += best / 4;
        }
        // Among equals, tables are what people mean most often.
        score += match entry.kind {
            ObjectKind::Relation(_) => 60,
            ObjectKind::Routine(_) | ObjectKind::Schema => 40,
            ObjectKind::Column => 20,
            _ => 0,
        };
        Some(if entry.system { score - 300 } else { score })
    }

    fn text(&self, range: &Range<u32>) -> &str {
        &self.names[range.start as usize..range.end as usize]
    }

    fn object(&self, entry: &Entry) -> ObjectRef {
        let name = self.text(&entry.name);
        let Some(schema) = entry.schema else {
            return ObjectRef::server(entry.kind, name);
        };
        let schema = &self.schemas[schema as usize];
        match entry.kind {
            ObjectKind::Schema => ObjectRef::schema(schema.clone()),
            kind if kind.is_part() => {
                let table = ObjectName::new(schema.clone(), self.text(&entry.table));
                ObjectRef::new(kind, table).with_detail(name)
            }
            ObjectKind::Routine(_) => {
                ObjectRef::new(entry.kind, ObjectName::new(schema.clone(), name))
                    .with_detail(self.text(&entry.signature))
            }
            _ => ObjectRef::new(entry.kind, ObjectName::new(schema.clone(), name)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use crate::catalog::{Column, Event, Relation, Routine, Schema};

    fn word(text: &str) -> Vec<char> {
        text.chars().collect()
    }

    fn matched(name: &str, text: &str) -> Option<String> {
        let (_, ranges) = fuzzy(name, &word(text))?;
        Some(
            ranges
                .into_iter()
                .map(|range| &name[range])
                .collect::<Vec<_>>()
                .join("|"),
        )
    }

    #[test]
    fn letters_are_found_where_one_means_them() {
        assert_eq!(matched("customers", "cust").as_deref(), Some("cust"));
        assert_eq!(matched("order_items", "oi").as_deref(), Some("o|i"));
        assert_eq!(matched("OrderItems", "oi").as_deref(), Some("O|I"));
        assert_eq!(matched("order_items", "ordit").as_deref(), Some("ord|it"));
        assert_eq!(matched("misc_items", "it").as_deref(), Some("it"));
        assert_eq!(matched("Größe", "ß").as_deref(), Some("ß"));
        assert_eq!(matched("ÄPFEL", "äpf").as_deref(), Some("ÄPF"));
        assert_eq!(matched("customers", "customersx"), None);
        assert_eq!(matched("customers", "sc"), None);
        assert_eq!(matched("", "a"), None);
    }

    #[test]
    fn closer_names_come_first() {
        let score = |name: &str| fuzzy(name, &word("order")).map_or(0, |(score, _)| score);
        let names = [
            "order",
            "orders",
            "order_items",
            "old_orders",
            "reorder",
            "o_r_d_e_r",
        ];
        for pair in names.windows(2) {
            assert!(score(pair[0]) > score(pair[1]), "{pair:?}");
        }
    }

    fn catalog(tables: usize) -> Catalog {
        let column = |name: &str| Column {
            name: name.into(),
            ..Column::default()
        };
        let relation = |ix: usize| Relation {
            name: format!("table_{ix}"),
            columns: ["id", "name", "created_at", "updated_at", "customer_id"]
                .map(column)
                .into(),
            ..Relation::default()
        };
        let mut shop = Schema {
            name: "shop".into(),
            loaded: true,
            relations: (0..tables).map(relation).collect(),
            ..Schema::default()
        };
        shop.relations.push(Relation {
            name: "customers".into(),
            columns: vec![column("mail")],
            ..Relation::default()
        });
        shop.routines = ["integer", "text"]
            .map(|signature| Routine {
                name: "find".into(),
                signature: signature.into(),
                ..Routine::default()
            })
            .into();
        let system = Schema {
            name: "pg_catalog".into(),
            system: true,
            relations: vec![Relation {
                name: "customers".into(),
                ..Relation::default()
            }],
            ..Schema::default()
        };
        Catalog {
            schemas: vec![system.into(), shop.into()],
            server: None,
        }
    }

    #[test]
    fn words_before_the_last_narrow_it_down() {
        let index = NameIndex::new(&catalog(3));
        let search = |text: &str, kinds| -> Vec<String> {
            let found = index.search(&NameQuery::new(text), kinds, 10);
            let names = found.iter().map(|found| match &found.object.detail {
                Some(detail) => format!("{} {detail}", found.object.name),
                None => found.object.name.to_string(),
            });
            names.collect()
        };
        assert_eq!(search("customers", KindFilter::All)[0], "shop.customers");
        assert_eq!(
            search("cust mail", KindFilter::All),
            ["shop.customers mail"]
        );
        assert_eq!(
            search("table_1.cust", KindFilter::All),
            ["shop.table_1 customer_id"]
        );
        assert_eq!(
            search("pg.cust", KindFilter::Relations)[0],
            "pg_catalog.customers"
        );
        assert_eq!(
            search("find", KindFilter::Routines),
            ["shop.find integer", "shop.find text"]
        );
        assert_eq!(search("find", KindFilter::Columns), Vec::<String>::new());
        assert_eq!(search("", KindFilter::All), Vec::<String>::new());
        assert_eq!(search("\"customers\"", KindFilter::Relations).len(), 2);
    }

    #[test]
    fn quotes_and_events() {
        let mut catalog = catalog(1);
        let event = Event {
            name: "nightly".into(),
            ..Event::default()
        };
        let shop = catalog.schemas.iter_mut().find(|s| s.name == "shop");
        Arc::make_mut(shop.unwrap()).events.push(event);
        let index = NameIndex::new(&catalog);
        for text in ["`shop`.`nightly`", "\"shop\".night"] {
            let found = index.search(&NameQuery::new(text), KindFilter::All, 9);
            assert_eq!(found[0].object.kind, ObjectKind::Event, "{text}");
        }
    }

    #[test]
    fn the_limit_keeps_the_best() {
        let index = NameIndex::new(&catalog(500));
        assert_eq!(index.len(), 500 * 6 + 1 + 2 + 2 + 1 + 1);
        let query = NameQuery::new("table_499");
        let found = index.search(&query, KindFilter::All, 1);
        assert_eq!(found[0].object.name.name, "table_499");
    }
}
