//! Compares the parts of two tables: constraints, foreign keys, indexes,
//! triggers, policies, rules, and statistics.

use super::super::{relation, wrapped};
use super::{Pairs, pairs};
use crate::{
    Dialect as _,
    catalog::*,
    dialect::{TokenKind, tokens},
    postgres::PostgresDialect,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PartKind {
    Constraint,
    ForeignKey,
    Index,
    Trigger,
    Policy,
    Rule,
    Statistics,
}

/// All parts of two versions of a table, put together. What comes from a
/// parent table is left to that, unless the table is `moved` to another one.
pub struct Parts<'x> {
    pub constraints: Pairs<'x, Constraint>,
    pub foreign_keys: Pairs<'x, ForeignKey>,
    pub indexes: Pairs<'x, Index>,
    pub triggers: Pairs<'x, Trigger>,
    pub policies: Pairs<'x, Policy>,
    pub rules: Pairs<'x, Rule>,
    pub statistics: Pairs<'x, Statistics>,
}

impl<'x> Parts<'x> {
    pub fn new(
        old: &'x Relation,
        new: &'x Relation,
        moved: bool,
        is_remade: impl Fn(PartKind, &str) -> bool,
    ) -> Self {
        let own = |inherited: bool| moved || !inherited;
        // A table that is attached gets these from its new parent.
        fn given<T>(mut pairs: Pairs<T>, inherited: impl Fn(&T) -> bool) -> Pairs<T> {
            pairs.new.retain(|part| !inherited(part));
            pairs
        }
        Self {
            constraints: given(
                pairs(
                    old.constraints
                        .iter()
                        .filter(|c| own(c.inherited))
                        .collect(),
                    new.constraints
                        .iter()
                        .filter(|c| own(c.inherited))
                        .collect(),
                    |part| &part.name,
                    same_constraint,
                    |part| is_remade(PartKind::Constraint, &part.name),
                ),
                |part| part.inherited && part.kind != ConstraintKind::Check,
            ),
            foreign_keys: given(
                pairs(
                    old.foreign_keys
                        .iter()
                        .filter(|k| own(k.inherited))
                        .collect(),
                    new.foreign_keys
                        .iter()
                        .filter(|k| own(k.inherited))
                        .collect(),
                    |part| &part.name,
                    same_foreign_key,
                    |part| is_remade(PartKind::ForeignKey, &part.name),
                ),
                |part| part.inherited,
            ),
            indexes: given(
                pairs(
                    old.indexes
                        .iter()
                        .filter(|i| !i.constraint && own(i.inherited))
                        .collect(),
                    new.indexes
                        .iter()
                        .filter(|i| !i.constraint && own(i.inherited))
                        .collect(),
                    |part| &part.name,
                    same_index,
                    |part| is_remade(PartKind::Index, &part.name),
                ),
                |part| part.inherited,
            ),
            triggers: given(
                pairs(
                    old.triggers.iter().filter(|t| own(t.inherited)).collect(),
                    new.triggers.iter().filter(|t| own(t.inherited)).collect(),
                    |part| &part.name,
                    |a, b| nameless(&a.definition) == nameless(&b.definition),
                    |part| is_remade(PartKind::Trigger, &part.name),
                ),
                |part| part.inherited,
            ),
            policies: pairs(
                old.policies.iter().collect(),
                new.policies.iter().collect(),
                |part| &part.name,
                // The rest can be changed.
                |a, b| {
                    (&a.command, a.permissive) == (&b.command, b.permissive)
                        && !(a.using.is_some() && b.using.is_none())
                        && !(a.check.is_some() && b.check.is_none())
                },
                |part| is_remade(PartKind::Policy, &part.name),
            ),
            rules: pairs(
                old.rules.iter().collect(),
                new.rules.iter().collect(),
                |part| &part.name,
                |a, b| nameless(&a.definition) == nameless(&b.definition),
                |part| is_remade(PartKind::Rule, &part.name),
            ),
            statistics: pairs(
                old.statistics.iter().collect(),
                new.statistics.iter().collect(),
                |part| &part.name.name,
                |a, b| {
                    a.name.schema == b.name.schema
                        && nameless(&a.definition) == nameless(&b.definition)
                },
                |part| is_remade(PartKind::Statistics, &part.name.name),
            ),
        }
    }
}

fn same_constraint(a: &Constraint, b: &Constraint) -> bool {
    a.kind == b.kind && checked(&a.definition) == checked(&b.definition)
}

/// Without what can be changed later.
fn checked(definition: &str) -> &str {
    let definition = definition.trim();
    definition.strip_suffix(" NOT VALID").unwrap_or(definition)
}

fn same_foreign_key(a: &ForeignKey, b: &ForeignKey) -> bool {
    let bare = |key: &ForeignKey| {
        let definition = checked(&key.definition);
        let definition = definition
            .strip_suffix(" INITIALLY DEFERRED")
            .unwrap_or(definition);
        definition
            .strip_suffix(" DEFERRABLE")
            .unwrap_or(definition)
            .to_owned()
    };
    bare(a) == bare(b)
}

fn same_index(a: &Index, b: &Index) -> bool {
    // An index that failed to build is no use.
    if a.valid != b.valid {
        return false;
    }
    if a.keys.is_empty() || b.keys.is_empty() {
        return nameless(&a.definition) == nameless(&b.definition);
    }
    (&a.method, a.unique, &a.keys, &a.included) == (&b.method, b.unique, &b.keys, &b.included)
        && a.predicate.as_deref().map(wrapped) == b.predicate.as_deref().map(wrapped)
        && a.nulls_not_distinct == b.nulls_not_distinct
}

/// The statement that creates a part, without the name of the part.
fn nameless(definition: &str) -> String {
    let mut previous = "";
    for token in tokens(definition, PostgresDialect.lex_rules()) {
        if token.kind == TokenKind::Comment {
            continue;
        }
        let text = &definition[token.range.clone()];
        let is_word = ["INDEX", "TRIGGER", "RULE", "STATISTICS"].contains(&previous);
        if is_word {
            let rest = &definition[token.range.end..];
            // Statistics have a schema as well.
            let rest = match rest.strip_prefix('.') {
                Some(name) => {
                    let first = tokens(name, PostgresDialect.lex_rules()).next();
                    first.map_or(name, |token| &name[token.range.end..])
                }
                None => rest,
            };
            return format!("{}{rest}", &definition[..token.range.start]);
        }
        previous = text;
    }
    definition.to_owned()
}

/// What SQL refers to, as far as its words tell.
#[derive(Debug, Default)]
pub struct Mentions {
    /// Everything written as `schema.name`.
    pub objects: std::collections::HashSet<ObjectName>,
    pub words: std::collections::HashSet<String>,
}

impl Mentions {
    pub fn of(sql: &str) -> Self {
        let mut mentions = Self::default();
        mentions.add(sql);
        mentions
    }

    pub fn add(&mut self, sql: &str) {
        let mut before: Option<String> = None;
        let mut dot = false;
        for token in tokens(sql, PostgresDialect.lex_rules()) {
            let text = &sql[token.range.clone()];
            match token.kind {
                TokenKind::Comment => {}
                TokenKind::Word | TokenKind::QuotedIdentifier => {
                    let name = super::super::parts::name_of_token(text);
                    if let (true, Some(schema)) = (dot, &before) {
                        let object = ObjectName::new(schema.clone(), name.clone());
                        self.objects.insert(object);
                    }
                    self.words.insert(name.clone());
                    before = Some(name);
                    dot = false;
                }
                // `nextval('shop.orders_id_seq'::regclass)`
                TokenKind::String => {
                    let inner = text.trim_matches('\'').replace("''", "'");
                    let mut names = relation::unquoted(&inner).into_iter();
                    if let (Some(schema), Some(name), None) =
                        (names.next(), names.next(), names.next())
                    {
                        self.objects.insert(ObjectName::new(schema, name));
                    }
                    (before, dot) = (None, false);
                }
                _ if text == "." && before.is_some() => dot = true,
                _ => (before, dot) = (None, false),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_alone_makes_no_difference() {
        assert_eq!(
            nameless("CREATE UNIQUE INDEX \"a b\" ON s.t USING btree (id)"),
            nameless("CREATE UNIQUE INDEX c ON s.t USING btree (id)")
        );
        assert_eq!(
            nameless("CREATE STATISTICS s.a ON x, y FROM s.t"),
            nameless("CREATE STATISTICS s.\"B\" ON x, y FROM s.t")
        );
        assert_ne!(
            nameless("CREATE TRIGGER a BEFORE INSERT ON s.t"),
            nameless("CREATE TRIGGER a AFTER INSERT ON s.t")
        );
    }

    #[test]
    fn mentions_see_names_with_their_schema() {
        let mentions = Mentions::of("shop.f(a, 'shop.\"S q\"'::regclass) + 'b'::shop.mood");
        for name in ["f", "S q", "mood"] {
            assert!(
                mentions.objects.contains(&ObjectName::new("shop", name)),
                "{name}"
            );
        }
        assert!(mentions.words.contains("a"));
        assert!(!mentions.words.contains("b"));
    }
}
