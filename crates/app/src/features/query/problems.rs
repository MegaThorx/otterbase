//! Checks the SQL of a tab while it is written, and shows what is wrong.
//!
//! A wrong alarm is worse than a missed mistake. Before the first mark about a
//! name appears, the server is asked whether the catalog is still right, and
//! what stands at the cursor is left alone until typing has stopped for a
//! while.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::{Duration, Instant},
};

use gpui_kit::{
    base::input::{Diagnostic, DiagnosticSeverity},
    component::{
        ActiveTheme as _,
        input::{
            EditorState, OverviewRulerDecoration, OverviewRulerDecorationCollection,
            OverviewRulerLane, Rope, RopeExt as _,
        },
    },
    *,
};
use otterbase_core::{
    Dialect, ServerInfo, Session,
    catalog::{Catalog, Introspect, Schemas},
    dialect::Statement,
    sql::{
        check::{Check, Fix, Known, Touched, check, names, outdated},
        params::parameters,
    },
};
use uuid::Uuid;

use super::QueryEditor;
use crate::{registry::Setting, state::State};

/// How long typing has to pause before anything is checked.
const AFTER_TYPING: Duration = Duration::from_millis(300);
/// How much longer it takes until the word at the cursor counts as finished.
const AT_CURSOR: Duration = Duration::from_millis(1200);
/// Longer texts aren't checked, as each pause would make a copy.
pub(super) const MAX_LENGTH: usize = 2_000_000;
/// With more, nobody reads them, and drawing them takes time.
const MAX_SHOWN: usize = 300;
/// How long an answer about names counts. Others can change them.
const TRUSTED: Duration = Duration::from_secs(30);
/// Statements that the server reads at once.
const MAX_EXAMINED: usize = 10;

/// Each check with its switch, its title, and what it means.
pub(super) static CHECKS: [(Check, Setting<bool>, &str, &str); 8] = [
    (
        Check::Syntax,
        Setting::new("query.check.syntax", true),
        "Mark mistakes in the syntax",
        "Only where they are certain.",
    ),
    (
        Check::Names,
        Setting::new("query.check.names", true),
        "Mark unknown names",
        "Schemas, tables, columns, functions, and aliases that don't exist or aren't clear.",
    ),
    (
        Check::ValueCount,
        Setting::new("query.check.values", true),
        "Mark a wrong number of values",
        "In INSERT, and between the parts of a UNION.",
    ),
    (
        Check::Grouping,
        Setting::new("query.check.grouping", true),
        "Mark columns missing in GROUP BY",
        "They need to be grouped, or to be in an aggregate function.",
    ),
    (
        Check::Joins,
        Setting::new("query.check.joins", true),
        "Mark missing join conditions",
        "Without one, each row is combined with every row of the other table.",
    ),
    (
        Check::MissingWhere,
        Setting::new("query.check.where", true),
        "Mark UPDATE and DELETE without WHERE",
        "They change every row of the table.",
    ),
    (
        Check::NullComparison,
        Setting::new("query.check.null", true),
        "Mark comparisons with NULL",
        "“= NULL” is never true.",
    ),
    (
        Check::UnusedCte,
        Setting::new("query.check.unused", true),
        "Mark unused WITH queries",
        "They only make the statement longer.",
    ),
];

/// Off at first, because servers write mistakes into their log.
pub(super) static ASK_SERVER: Setting<bool> = Setting::new("query.check.server", false);

fn switched_off(cx: &App) -> HashSet<Check> {
    let off = CHECKS.iter().filter(|(_, setting, ..)| !setting.get(cx));
    off.map(|(check, ..)| *check).collect()
}

/// Something wrong with the text of a tab.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub range: Range<usize>,
    /// What stands there, to notice when it has moved or changed.
    text: Arc<str>,
    pub message: SharedString,
    pub is_error: bool,
    /// The titles of its fixes.
    pub fixes: Arc<[SharedString]>,
    /// Whether it says how the statement as a whole is written.
    is_syntax: bool,
    /// All names of the statement, if the catalog has to be right for this.
    names: Option<Arc<BTreeSet<String>>>,
}

impl Found {
    fn is_same(&self, other: &Self) -> bool {
        self.message == other.message && self.text == other.text
    }
}

/// What is known about the mistakes in a tab.
pub(super) struct Problems {
    /// Those on show, in the order of the text.
    shown: Vec<Found>,
    /// What the server said about the last run.
    from_run: Option<Found>,
    /// The length of the text the ranges belong to.
    length: usize,
    /// What this tab's session has changed and only it knows.
    touched: Touched,
    /// The same for changes that everybody sees once they are committed.
    uncommitted: Touched,
    cache: Arc<Mutex<Cache>>,
    /// Names about which the server and the catalog agreed, and when.
    trusted: HashMap<Arc<BTreeSet<String>>, Instant>,
    /// Schemas that were read again because they didn't, and when.
    read_again: HashMap<String, Instant>,
    /// The catalog that was used last.
    catalog: Option<Arc<Catalog>>,
    work: Task<()>,
    ruler: OverviewRulerDecorationCollection,
}

/// The problems of each statement, as long as nothing else has changed.
#[derive(Default)]
struct Cache {
    key: Option<Key>,
    statements: HashMap<String, Arc<Vec<Found>>>,
    /// What the server said about statements.
    examined: HashMap<String, Result<(), Mistake>>,
}

/// Why a statement can't run, as the server says.
#[derive(Clone)]
struct Mistake {
    offset: usize,
    message: String,
    is_syntax: bool,
}

#[derive(Clone)]
struct Key {
    /// Doesn't keep the snapshot, but its address, so that no later one can be
    /// taken for it.
    catalog: Option<Weak<Catalog>>,
    path: Option<Arc<[String]>>,
    touched: Touched,
    off: HashSet<Check>,
    /// The address of its grammar.
    grammar: usize,
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        let is_same_catalog = match (&self.catalog, &other.catalog) {
            (Some(one), Some(other)) => one.ptr_eq(other),
            (one, other) => one.is_none() && other.is_none(),
        };
        is_same_catalog
            && self.path == other.path
            && self.touched == other.touched
            && self.off == other.off
            && self.grammar == other.grammar
    }
}

/// Everything a check needs, so that it can run on another thread.
#[derive(Clone)]
pub(super) struct Facts {
    pub text: Rope,
    pub dialect: &'static dyn Dialect,
    pub catalog: Option<Arc<Catalog>>,
    /// `None` until the server has said it.
    pub path: Option<Arc<[String]>>,
    pub touched: Touched,
    pub off: HashSet<Check>,
    /// `None` without a connection.
    pub server: Option<ServerInfo>,
}

impl Facts {
    /// Finds everything wrong, in the order of the text. Statements without a
    /// change since the last time aren't read again.
    fn check(self, cache: &Mutex<Cache>) -> Checked {
        let sql = self.text.to_string();
        let statements = self.dialect.split(&sql);
        let mut touched = Touched::of(&sql, &statements, self.dialect);
        touched.extend(&self.touched);
        let key = Key {
            catalog: self.catalog.as_ref().map(Arc::downgrade),
            path: self.path.clone(),
            touched: touched.clone(),
            off: self.off.clone(),
            grammar: self
                .dialect
                .grammar(self.server.as_ref())
                .map_or(0, |of| std::ptr::from_ref(of).addr()),
        };
        let mut old = {
            let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
            if cache.key.as_ref() != Some(&key) {
                cache.statements.clear();
                cache.key = Some(key.clone());
            }
            std::mem::take(&mut cache.statements)
        };
        let known = Known {
            catalog: self.catalog.as_deref(),
            search_path: self.path.as_deref(),
            touched: &touched,
            server: self.server.as_ref(),
        };
        let mut new: HashMap<String, Arc<Vec<Found>>> = HashMap::new();
        let mut found = Vec::new();
        for statement in &statements {
            let text = &sql[statement.body.clone()];
            let of_statement = match (new.get(text), old.remove(text)) {
                (Some(known), _) => known.clone(),
                (None, Some(known)) => {
                    new.insert(text.to_owned(), known.clone());
                    known
                }
                (None, None) => {
                    let fresh = Arc::new(check_one(text, self.dialect, &known, &self.off));
                    new.insert(text.to_owned(), fresh.clone());
                    fresh
                }
            };
            let start = statement.body.start;
            found.extend(of_statement.iter().map(|one| Found {
                range: one.range.start + start..one.range.end + start,
                ..one.clone()
            }));
        }
        let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
        // Another check may have started since, with a newer catalog.
        if cache.key.as_ref() == Some(&key) {
            cache.statements = new;
        }
        Checked {
            found,
            // With tables that only the script knows, the server is no judge.
            is_plain: touched.is_empty(),
            sql,
            statements,
        }
    }
}

/// The result of [`Facts::check`].
struct Checked {
    found: Vec<Found>,
    is_plain: bool,
    sql: String,
    statements: Vec<Statement>,
}

fn check_one(
    text: &str,
    dialect: &'static dyn Dialect,
    known: &Known,
    off: &HashSet<Check>,
) -> Vec<Found> {
    let mut all_names = None;
    let problems = check(text, dialect, known, off);
    let found = problems.into_iter().filter_map(|problem| {
        let names = match problem.kind.needs_catalog() {
            true => {
                let names = all_names.get_or_insert_with(|| names(text, dialect).map(Arc::new));
                // Nobody can say whether it is true.
                Some(names.clone()?)
            }
            false => None,
        };
        Some(Found {
            text: text[problem.range.clone()].into(),
            range: problem.range,
            message: problem.message.into(),
            is_error: problem.kind.is_error(),
            fixes: problem
                .fixes
                .into_iter()
                .map(|fix| fix.title.into())
                .collect(),
            is_syntax: problem.kind.check() == Check::Syntax,
            names,
        })
    });
    found.collect()
}

impl Problems {
    pub fn new(ruler: OverviewRulerDecorationCollection) -> Self {
        Self {
            shown: Vec::new(),
            from_run: None,
            length: 0,
            touched: Touched::default(),
            uncommitted: Touched::default(),
            cache: Arc::default(),
            trusted: HashMap::new(),
            read_again: HashMap::new(),
            catalog: None,
            work: Task::ready(()),
            ruler,
        }
    }

    fn is_trusted(&self, found: &Found) -> bool {
        let Some(names) = &found.names else {
            return true;
        };
        let at = self.trusted.get(names);
        at.is_some_and(|at| at.elapsed() < TRUSTED)
    }

    /// Moves everything along with a change of the text at the cursor. What
    /// was changed itself goes away.
    fn follow(&mut self, text: &Rope, cursor: usize) {
        let grown = text.len() as isize - self.length as isize;
        self.length = text.len();
        let stays = |found: &mut Found| {
            let moved = |by: isize| {
                let start = found.range.start.checked_add_signed(by)?;
                let end = start + found.text.len();
                let is_there = end <= text.len()
                    && text.is_char_boundary(start)
                    && text.is_char_boundary(end)
                    && text.slice(start..end).chars().eq(found.text.chars());
                is_there.then_some(start..end)
            };
            let is_behind = found.range.start.saturating_add_signed(grown) >= cursor;
            let (first, second) = if is_behind { (grown, 0) } else { (0, grown) };
            match moved(first).or_else(|| moved(second)) {
                Some(range) => found.range = range,
                None => return false,
            }
            true
        };
        self.shown.retain_mut(stays);
        self.from_run = self.from_run.take().filter_map_mut(stays);
    }
}

trait FilterMut: Sized {
    fn filter_map_mut(self, keep: impl FnOnce(&mut Found) -> bool) -> Self;
}

impl FilterMut for Option<Found> {
    fn filter_map_mut(mut self, keep: impl FnOnce(&mut Found) -> bool) -> Self {
        if !self.as_mut().is_some_and(keep) {
            self = None;
        }
        self
    }
}

impl QueryEditor {
    /// Everything wrong with the text, as far as it is on show.
    pub fn problems(&self) -> impl Iterator<Item = &Found> {
        self.problems.from_run.iter().chain(&self.problems.shown)
    }

    /// As if the server had been asked long ago.
    #[cfg(test)]
    pub fn forget_answers(&mut self) {
        self.problems.trusted.clear();
        self.problems.read_again.clear();
    }

    pub(super) fn facts(&self, cx: &App) -> Facts {
        let connection = self.next_connection(cx);
        let state = State::global(cx);
        let mut touched = self.problems.touched.clone();
        touched.extend(&self.problems.uncommitted);
        Facts {
            text: self.editor.read(cx).text().clone(),
            dialect: self.dialect(cx),
            catalog: connection.and_then(|id| state.catalogs.read(cx).catalog(id)),
            path: self.path_known.then(|| self.search_path.clone()),
            touched,
            off: switched_off(cx),
            server: connection.and_then(|id| {
                let open = state.connections.read(cx).connection(id)?;
                Some(open.server().clone())
            }),
        }
    }

    /// Keeps the marks where they belong until the new text is checked. The
    /// editor forgets them with every change.
    pub(super) fn text_moved(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let (text, cursor) = (editor.text().clone(), editor.cursor());
        let had_any = !self.problems.shown.is_empty();
        self.problems.follow(&text, cursor);
        self.draw_problems(cx);
        if had_any {
            // For the list of problems.
            cx.notify();
        }
        self.check_after(AFTER_TYPING, true, cx);
    }

    /// Checks again because something else than the text is different.
    pub fn check_again(&mut self, cx: &mut Context<Self>) {
        self.check_after(Duration::from_millis(50), false, cx);
    }

    /// The catalog may be another one. Others are read all the time.
    pub(super) fn catalog_changed(&mut self, cx: &mut Context<Self>) {
        let state = State::global(cx);
        let connection = self.next_connection(cx);
        let catalog = connection.and_then(|id| state.catalogs.read(cx).catalog(id));
        let is_same = match (&catalog, &self.problems.catalog) {
            (Some(new), Some(old)) => Arc::ptr_eq(new, old),
            (new, old) => new.is_none() && old.is_none(),
        };
        if !is_same {
            self.problems.catalog = catalog;
            self.check_again(cx);
        }
    }

    /// Remembers what the session of this tab is about to change.
    pub(super) fn session_runs(&mut self, sql: &str, cx: &mut Context<Self>) {
        let dialect = self.dialect(cx);
        let statements = dialect.split(sql);
        let mut touched = Touched::of_session(sql, &statements, dialect);
        touched.extend(&self.problems.touched);
        self.problems.touched = touched;
        let changes = Touched::of(sql, &statements, dialect);
        self.problems.uncommitted.extend(&changes);
        if !changes.is_empty() {
            self.check_again(cx);
        }
    }

    /// Once a change is committed, the server tells others about it as well.
    pub(super) fn session_rests(&mut self, cx: &mut Context<Self>) {
        let problems = &mut self.problems;
        if !problems.uncommitted.is_empty() {
            problems.uncommitted = Touched::default();
            problems.trusted.clear();
            problems.read_again.clear();
            self.check_again(cx);
        }
    }

    /// A new session knows nothing of what the old one did.
    pub(super) fn session_is_new(&mut self, cx: &mut Context<Self>) {
        self.problems.touched = Touched::default();
        self.session_rests(cx);
    }

    fn check_after(&mut self, wait: Duration, typing: bool, cx: &mut Context<Self>) {
        self.problems.work = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            Self::check_now(&this, typing, cx).await;
        });
    }

    /// For `--bench`: checks the text as if for the first time, then again with
    /// one more statement, and says how long both took and what was found.
    pub fn time_checks(&self, cx: &App) -> Task<(Duration, Duration, usize)> {
        let mut facts = self.facts(cx);
        cx.background_spawn(async move {
            let cache = Mutex::default();
            let started = Instant::now();
            let found = facts.clone().check(&cache).found.len();
            let first = started.elapsed();
            facts.text = format!("{}select 1;", facts.text).as_str().into();
            let started = Instant::now();
            facts.check(&cache);
            (first, started.elapsed(), found)
        })
    }

    /// `None` if the tab is gone. A change of the text drops all of this.
    async fn check_now(this: &WeakEntity<Self>, typing: bool, cx: &mut AsyncApp) -> Option<()> {
        let (facts, cache) = this
            .read_with(cx, |this, cx| {
                let facts = this.facts(cx);
                (facts.text.len() <= MAX_LENGTH).then(|| (facts, this.problems.cache.clone()))
            })
            .ok()??;
        let work = facts.clone();
        let of_cache = cache.clone();
        let mut checked = cx
            .background_spawn(async move { work.check(&of_cache) })
            .await;
        // What needs no server doesn't wait for it.
        this.update(cx, |this, cx| this.show_found(&checked.found, typing, cx))
            .ok()?;
        Self::confirm(this, &checked.found, &facts, cx).await?;
        Self::examine(this, &mut checked, &cache, cx).await?;
        this.update(cx, |this, cx| this.show_found(&checked.found, typing, cx))
            .ok()?;
        if typing {
            cx.background_executor().timer(AT_CURSOR).await;
            this.update(cx, |this, cx| this.show_found(&checked.found, false, cx))
                .ok()?;
        }
        Some(())
    }

    /// Asks the server whether the catalog is right about the names in the
    /// statements with problems, and reads it again if not.
    async fn confirm(
        this: &WeakEntity<Self>,
        found: &[Found],
        facts: &Facts,
        cx: &mut AsyncApp,
    ) -> Option<()> {
        let asked = this
            .read_with(cx, |this, cx| {
                let doubtful = found.iter().filter(|one| !this.problems.is_trusted(one));
                let sets: HashSet<_> = doubtful.filter_map(|one| one.names.clone()).collect();
                let connections = State::global(cx).connections.read(cx);
                let connection = connections.connection(this.next_connection(cx)?)?;
                // The rest has to wait until these are done.
                let sets: Vec<_> = sets.into_iter().take(20).collect();
                (!sets.is_empty()).then(|| (sets, connection.clone()))
            })
            .ok()?;
        let (Some((sets, connection)), Some(catalog)) = (asked, facts.catalog.clone()) else {
            return Some(());
        };
        let names: BTreeSet<String> = sets.iter().flat_map(|set| set.iter().cloned()).collect();
        let list: Vec<_> = names.iter().map(String::as_str).collect();
        let Some(query) = facts.dialect.names_query(&list) else {
            return Some(());
        };
        // Without an answer, nothing is said about them.
        let Ok(rows) = connection.metadata().fetch(&query).await else {
            return Some(());
        };
        let schemas = outdated(&catalog, &names, &rows);
        let id = connection.profile().id;
        this.update(cx, |this, cx| {
            let now = Instant::now();
            let problems = &mut this.problems;
            if schemas.is_empty() {
                problems.trusted.retain(|_, at| at.elapsed() < TRUSTED);
                problems
                    .trusted
                    .extend(sets.into_iter().map(|set| (set, now)));
                return;
            }
            // If reading didn't help, reading again won't either.
            problems.read_again.retain(|_, at| at.elapsed() < TRUSTED);
            let unread = schemas.into_iter();
            let unread: Vec<_> = unread
                .filter(|schema| !problems.read_again.contains_key(schema))
                .collect();
            for schema in &unread {
                problems.read_again.insert(schema.clone(), now);
            }
            if !unread.is_empty() {
                let what = Introspect {
                    schemas: Schemas::Named(unread),
                    ..Introspect::default()
                };
                let catalogs = State::global(cx).catalogs.clone();
                catalogs.update(cx, |catalogs, cx| catalogs.read(id, what, cx));
            }
        })
        .ok()
    }

    /// Lets the server read the statement at the cursor and those with errors,
    /// if the user wants that. It knows better than we do.
    async fn examine(
        this: &WeakEntity<Self>,
        checked: &mut Checked,
        cache: &Mutex<Cache>,
        cx: &mut AsyncApp,
    ) -> Option<()> {
        let wanted = this.read_with(cx, |this, cx| {
            let is_free = this.dialect(cx).examines_freely();
            let wanted = is_free || (ASK_SERVER.get(cx) && checked.is_plain);
            let connection = wanted.then(|| this.next_connection(cx)).flatten();
            let path = this.path_known.then(|| this.search_path.clone());
            let dialect = this.dialect(cx);
            Some((connection?, path?, dialect, this.editor.read(cx).cursor()))
        });
        let Some((connection, path, dialect, cursor)) = wanted.ok()? else {
            return Some(());
        };
        let is_free = dialect.examines_freely();
        let off = cx.update(|cx| switched_off(cx));
        let chosen = checked.statements.iter().filter(|statement| {
            if is_free {
                return true;
            }
            let has_error =
                |one: &Found| one.is_error && statement.range.contains(&one.range.start);
            (statement.range.start <= cursor && cursor <= statement.end)
                || checked.found.iter().any(has_error)
        });
        let chosen = chosen.map(|statement| statement.body.clone());
        let chosen: Vec<_> = chosen
            .filter(|range| is_free || can_examine(&checked.sql[range.clone()], dialect))
            .take(if is_free { MAX_SHOWN } else { MAX_EXAMINED })
            .collect();
        for range in chosen {
            let sql = checked.sql[range.clone()].to_owned();
            let known = {
                let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
                // Where asking is cheap, the answer is always the latest.
                cache.examined.get(&sql).filter(|_| !is_free).cloned()
            };
            let answer = match known {
                Some(known) => known,
                None => {
                    let Some(session) = examiner(connection, &path, dialect, cx).await else {
                        return Some(());
                    };
                    let answer = match session.examine(&sql).recv().await {
                        Ok(Some(Ok(()))) => Ok(()),
                        Ok(Some(Err(error))) => {
                            // The others may depend on what only the tab knows.
                            let Some(message) = dialect.certain_mistake(&error) else {
                                continue;
                            };
                            Err(Mistake {
                                offset: error.offset.unwrap_or(0),
                                message,
                                is_syntax: dialect.is_syntax_mistake(&error),
                            })
                        }
                        _ => continue,
                    };
                    let mut cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
                    if cache.examined.len() > 2 * MAX_SHOWN {
                        cache.examined.clear();
                    }
                    cache.examined.insert(sql.clone(), answer.clone());
                    answer
                }
            };
            let is_error_here = |one: &Found| one.is_error && range.contains(&one.range.start);
            match answer {
                Ok(()) => checked.found.retain(|one| !is_error_here(one)),
                // With tables that only the script or its session knows, only
                // the syntax is certain.
                Err(mistake) if !mistake.is_syntax && !checked.is_plain => {}
                Err(mistake)
                    if off.contains(match mistake.is_syntax {
                        true => &Check::Syntax,
                        false => &Check::Names,
                    }) => {}
                Err(mistake) if !checked.found.iter().any(is_error_here) => {
                    let word = word_at(&sql, mistake.offset);
                    checked.found.push(Found {
                        text: sql[word.clone()].into(),
                        range: range.start + word.start..range.start + word.end,
                        message: mistake.message.into(),
                        is_error: true,
                        fixes: Arc::default(),
                        is_syntax: mistake.is_syntax,
                        names: None,
                    });
                }
                Err(_) => {}
            }
        }
        checked.found.sort_by_key(|one| one.range.start);
        Some(())
    }

    /// Shows what was found. While somebody types, new marks at the cursor
    /// have to wait.
    fn show_found(&mut self, found: &[Found], typing: bool, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let cursor = editor.cursor();
        self.problems.length = editor.text().len();
        let here = self.statement_around(cursor);
        let shown = found.iter().filter(|one| {
            let was_shown = self.problems.shown.iter().any(|old| old.is_same(one));
            let is_unfinished = typing
                && ((one.range.start <= cursor + 1 && cursor <= one.range.end + 1)
                    || (one.is_syntax && here.contains(&one.range.start)));
            // What was right a moment ago stays until there is an answer.
            (was_shown && typing) || (self.problems.is_trusted(one) && !is_unfinished)
        });
        let shown: Vec<_> = shown.take(MAX_SHOWN).cloned().collect();
        if shown != self.problems.shown {
            self.problems.shown = shown;
            self.draw_problems(cx);
            cx.notify();
        }
    }

    fn statement_around(&self, offset: usize) -> Range<usize> {
        let mut statements = self.statements.iter();
        let found = statements.find(|one| one.range.start <= offset && offset <= one.end);
        found.map_or(0..0, |one| one.range.start..one.end + 1)
    }

    /// Shows what the server said about a run, next to what we found.
    pub(super) fn set_run_error(
        &mut self,
        range: Range<usize>,
        message: SharedString,
        cx: &mut Context<Self>,
    ) {
        let text = self.editor.read(cx).text().clone();
        self.problems.length = text.len();
        self.problems.from_run = Some(Found {
            text: text.slice(range.clone()).to_string().into(),
            range,
            message,
            is_error: true,
            fixes: Arc::default(),
            is_syntax: false,
            names: None,
        });
        self.draw_problems(cx);
    }

    pub(super) fn clear_run_error(&mut self, cx: &mut Context<Self>) {
        if self.problems.from_run.take().is_some() {
            self.draw_problems(cx);
        }
    }

    /// Puts all marks into the text and next to the scrollbar.
    pub(super) fn draw_problems(&mut self, cx: &mut Context<Self>) {
        let (danger, warning) = (cx.theme().danger, cx.theme().warning);
        let problems = &self.problems;
        let mut all: Vec<_> = problems.from_run.iter().chain(&problems.shown).collect();
        all.sort_by_key(|one| one.range.start);
        let marks = all.iter().map(|one| {
            OverviewRulerDecoration::new(one.range.clone())
                .with_lane(OverviewRulerLane::Right)
                .with_color(if one.is_error { danger } else { warning })
        });
        problems.ruler.set(marks.collect(), cx);
        self.editor.update(cx, |editor, cx| {
            let text = editor.text().clone();
            let Some(diagnostics) = editor.diagnostics_mut() else {
                return;
            };
            if diagnostics.is_empty() && all.is_empty() {
                return;
            }
            diagnostics.reset(&text);
            for one in all {
                let range = visible(&text, &one.range);
                let range =
                    text.offset_to_position(range.start)..text.offset_to_position(range.end);
                let severity = match one.is_error {
                    true => DiagnosticSeverity::Error,
                    false => DiagnosticSeverity::Warning,
                };
                let message = markdown(&one.message);
                diagnostics.push(Diagnostic::new(range, message).with_severity(severity));
            }
            cx.notify();
        });
    }

    /// Goes to the problem after the cursor, or before it, and around the end.
    pub(super) fn step_problem(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.editor.read(cx).cursor();
        let mut starts: Vec<_> = self
            .problems
            .shown
            .iter()
            .map(|one| one.range.start)
            .collect();
        starts.extend(self.problems.from_run.iter().map(|one| one.range.start));
        starts.sort_unstable();
        let next = match forward {
            true => starts.iter().find(|at| **at > cursor).or(starts.first()),
            false => starts.iter().rfind(|at| **at < cursor).or(starts.last()),
        };
        if let Some(next) = next {
            self.go_to(*next, window, cx);
        }
    }

    /// Puts the cursor somewhere and shows that place.
    pub fn go_to(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| {
            let position = editor.text().offset_to_position(offset);
            editor.set_cursor_position(position, window, cx);
            editor.focus(window, cx);
        });
    }
}

/// An empty range can't be seen, so it takes the character next to it.
fn visible(text: &Rope, range: &Range<usize>) -> Range<usize> {
    if !range.is_empty() {
        return range.clone();
    }
    let at = range.start.min(text.len());
    let after = text.ceil_char_boundary((at + 1).min(text.len()));
    let is_line_end = text.slice(at..after).chars().all(char::is_whitespace);
    match is_line_end && at > 0 {
        true => text.floor_char_boundary(at - 1)..at,
        false => at..after,
    }
}

/// Only statements that have no effect until they run, and can be read without
/// the values of parameters.
fn can_examine(sql: &str, dialect: &dyn Dialect) -> bool {
    let first = sql.split(|c: char| !c.is_ascii_alphabetic()).next();
    let first = first.unwrap_or_default().to_ascii_lowercase();
    let words = [
        "select", "insert", "replace", "update", "delete", "merge", "values", "table", "with",
    ];
    words.contains(&first.as_str())
        && parameters(sql, dialect)
            .iter()
            .all(|parameter| parameter.name.starts_with('$'))
}

fn word_at(sql: &str, offset: usize) -> Range<usize> {
    let start = sql.floor_char_boundary(offset.min(sql.len()));
    if let Some(quote) = sql[start..]
        .chars()
        .next()
        .filter(|c| matches!(c, '"' | '`'))
        && let Some(length) = sql[start + 1..].find(quote)
    {
        return start..start + length + 2;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let length: usize = sql[start..]
        .chars()
        .take_while(|c| is_word(*c))
        .map(char::len_utf8)
        .sum();
    start..sql.ceil_char_boundary((start + length.max(1)).min(sql.len()))
}

/// The popover of the kit reads its text as Markdown.
pub(super) fn markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_punctuation() && !matches!(c, '.' | ',' | ':' | '\'' | '"' | '/') {
            escaped.push('\\');
        }
        escaped.push(c);
        if c == '\n' {
            escaped.push('\n');
        }
    }
    escaped
}

/// Sessions that only read statements, one for each connection and path.
#[derive(Default)]
struct Examiners(HashMap<(Uuid, Arc<[String]>), Session>);

impl Global for Examiners {}

/// Never the session of a tab: in an open transaction, a mistake breaks it.
async fn examiner(
    id: Uuid,
    path: &Arc<[String]>,
    dialect: &'static dyn Dialect,
    cx: &mut AsyncApp,
) -> Option<Session> {
    let settings = dialect.examining_settings()?;
    let connection = cx.update(|cx| {
        let known = cx.default_global::<Examiners>();
        known.0.retain(|_, session| !session.is_closed());
        if let Some(session) = known.0.get(&(id, path.clone())) {
            return Err(session.clone());
        }
        let connections = State::global(cx).connections.read(cx);
        Ok(connections.connection(id).cloned())
    });
    let connection = match connection {
        Ok(connection) => connection?,
        Err(session) => return Some(session),
    };
    let session = connection.open_session().recv().await.ok()?.ok()?;
    session.fetch(settings).await.ok()?;
    if let Some(sql) = dialect.look_in(path) {
        session.fetch(&sql).await.ok()?;
    }
    // Only a session that looks for names in the same places can judge them.
    let rows = session.fetch(dialect.search_path_query()?).await.ok()?;
    let own: Vec<_> = rows.iter().map(|row| row.text(0).to_owned()).collect();
    if own != **path {
        return None;
    }
    cx.update(|cx| {
        let known = cx.default_global::<Examiners>();
        known.0.insert((id, path.clone()), session.clone());
    });
    Some(session)
}

/// Closes the sessions of a connection that is closed.
pub(super) fn forget_connection(id: Uuid, cx: &mut App) {
    let known = cx.default_global::<Examiners>();
    known.0.retain(|(connection, _), _| *connection != id);
}

/// What can be done at a place: the fixes of the problems there, or else of
/// the whole statement.
pub(super) fn fixes_at(facts: &Facts, sql: &str, range: Range<usize>) -> Vec<Fix> {
    let statements = facts.dialect.split(sql);
    let mut touched = Touched::of(sql, &statements, facts.dialect);
    touched.extend(&facts.touched);
    let known = Known {
        catalog: facts.catalog.as_deref(),
        search_path: facts.path.as_deref(),
        touched: &touched,
        server: facts.server.as_ref(),
    };
    let mut fixes = Vec::new();
    for statement in &statements {
        if statement.end < range.start || statement.range.start > range.end {
            continue;
        }
        let start = statement.body.start;
        let text = &sql[statement.body.clone()];
        let problems = check(text, facts.dialect, &known, &facts.off);
        let is_here = |one: &Range<usize>| {
            one.start + start <= range.end + 1 && range.start <= one.end + start + 1
        };
        let any_here = problems.iter().any(|one| is_here(&one.range));
        let chosen = problems.into_iter();
        for problem in chosen.filter(|one| !any_here || is_here(&one.range)) {
            fixes.extend(problem.fixes.into_iter().map(|mut fix| {
                for (range, _) in &mut fix.edits {
                    *range = range.start + start..range.end + start;
                }
                fix.cursor = fix.cursor.map(|at| at + start);
                fix
            }));
        }
    }
    fixes
}

/// Makes several changes as one step that can be undone.
pub(super) fn apply_edits(
    editor: &mut EditorState,
    edits: &[(Range<usize>, String)],
    cursor: Option<usize>,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) {
    let (Some((first, _)), Some((last, _))) = (edits.first(), edits.last()) else {
        return;
    };
    let whole = first.start..last.end;
    let mut text = String::new();
    let mut at = whole.start;
    for (range, new) in edits {
        text.push_str(&editor.text().slice(at..range.start).to_string());
        text.push_str(new);
        at = range.end;
    }
    let old = editor.cursor();
    // Behind the same character as before.
    let shift: isize = edits
        .iter()
        .filter(|(range, _)| range.end <= old)
        .map(|(range, new)| new.len() as isize - range.len() as isize)
        .sum();
    let cursor = cursor.unwrap_or_else(|| old.saturating_add_signed(shift));
    editor.set_selected_range(whole, cx);
    editor.replace(text, window, cx);
    let cursor = editor
        .text()
        .floor_char_boundary(cursor.min(editor.text().len()));
    editor.set_selected_range(cursor..cursor, cx);
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use otterbase_core::{
        catalog::{Catalog, Schema},
        driver,
    };

    use super::{Cache, Facts, Touched};

    /// A new snapshot often gets the place in memory of the one before.
    #[test]
    fn answers_never_outlive_their_catalog() {
        let cache = Mutex::<Cache>::default();
        let check = |schemas: &[&str]| {
            let schemas = schemas.iter().map(|name| {
                Arc::new(Schema {
                    name: (*name).to_owned(),
                    loaded: true,
                    ..Schema::default()
                })
            });
            let facts = Facts {
                text: "select * from there.a".into(),
                dialect: driver::by_id("postgres").unwrap().dialect(),
                catalog: Some(Arc::new(Catalog {
                    schemas: schemas.collect(),
                    server: None,
                })),
                path: None,
                server: Default::default(),
                touched: Touched::default(),
                off: Default::default(),
            };
            facts.check(&cache).found[0].message.to_string()
        };
        for _ in 0..50 {
            assert!(check(&["here"]).contains("no schema"));
            assert!(check(&["here", "there"]).contains("no table"));
        }
    }
}
