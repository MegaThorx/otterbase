//! The page that compares the rows of tables, and makes those of one side
//! like those of the other.

mod grid;
mod pair;

use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        resizable::{h_resizable, resizable_panel, v_resizable},
        spinner::Spinner,
        table::{DataTable, TableEvent, TableState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Stored,
    catalog::{Catalog, ObjectName, RelationKind},
    compare::{
        Comparison, Other, RowChoice, RowState, Sync, SyncOptions, SyncRows, Synced, TableDiff,
        TablePair, TableSync, Then,
    },
    driver,
    transfer::{Control, ErrorKind, Job, JobError, Report, Running},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use self::grid::{DiffRows, Rows, Ticked, as_state};
use super::{
    dialogs::{AskFile, Review, ask_file, review},
    list::{ListPlace, TableList, table_list},
    load,
    side::{Chosen, Side, SideChanged, Takes, connection_name, short_names},
};
use crate::{
    features::{schedule, transfer::run},
    registry::{Document, DocumentEvent, Saved},
    state::State,
    ui::{
        self,
        diff::{state_color, state_sign},
    },
};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    now: Chosen,
    wanted: Chosen,
    /// Those that aren't just two tables with the same name.
    pairs: Vec<TablePair>,
    /// If there are any, only these are ticked at first.
    only: Vec<ObjectName>,
    off: Vec<ObjectName>,
    choice: RowChoice,
    options: SyncOptions,
}

impl Kept {
    /// `only` are the tables that the user pointed at.
    pub fn new(now: Chosen, wanted: Chosen, only: Vec<ObjectName>) -> Self {
        Self {
            now,
            wanted,
            only,
            ..Self::default()
        }
    }

    pub fn saved(&self) -> Saved {
        Saved {
            connection: self.now.connection,
            state: serde_json::to_value(self).unwrap_or_default(),
            text: String::new(),
        }
    }
}

enum Progress {
    /// Nobody has compared it yet.
    New,
    Waiting,
    Reading(u64),
    Done {
        diff: Box<TableDiff>,
        except: BTreeMap<u64, RowState>,
    },
    Failed(SharedString),
}

struct Entry {
    pair: TablePair,
    is_on: bool,
    /// The user has changed it, so it doesn't just go away.
    by_hand: bool,
    progress: Progress,
}

impl Entry {
    fn diff(&self) -> Option<&TableDiff> {
        match &self.progress {
            Progress::Done { diff, .. } => Some(diff),
            _ => None,
        }
    }

    /// How many rows would change.
    fn count(&self, state: RowState) -> u64 {
        let Progress::Done { diff, except } = &self.progress else {
            return 0;
        };
        let off = except.values().filter(|other| **other == state).count();
        diff.rows.count(Some(state)) - off as u64
    }
}

enum News {
    Reading(u64),
    Compared(Result<Box<TableDiff>, SharedString>),
}

pub struct RowsPage {
    now: Entity<Side>,
    wanted: Entity<Side>,
    entries: Vec<Entry>,
    selected: Option<ObjectName>,
    /// What came back from an earlier run of the app.
    kept: Kept,
    choice: RowChoice,
    options: SyncOptions,
    comparing: Option<Task<()>>,
    /// Whether to compare as soon as the tables are known.
    is_waiting: bool,
    /// Works out what would run.
    preparing: Option<Task<()>>,
    error: Option<SharedString>,
    grid: Rows,
    list: ListPlace,
    focus: FocusHandle,
    _catalogs: Subscription,
}

impl EventEmitter<DocumentEvent> for RowsPage {}

/// The tables of a schema that rows can be compared or copied of.
pub fn tables(catalog: &Catalog, schema: &str) -> Vec<ObjectName> {
    let relations = catalog.schema(schema).map(|schema| &schema.relations);
    let relations = relations.into_iter().flatten().filter(|relation| {
        matches!(
            relation.kind,
            RelationKind::Table | RelationKind::PartitionedTable
        ) && relation.extension.is_none()
    });
    relations
        .map(|relation| ObjectName::new(schema, &relation.name))
        .collect()
}

/// The tables of a side, once they are known. Asks for them if they aren't.
pub fn tables_of(side: &Entity<Side>, cx: &mut App) -> Vec<ObjectName> {
    let side = side.read(cx);
    let (connection, schema) = (side.connection(cx), side.chosen(cx).schema);
    let (Some(catalog), Some(id), Some(schema)) = (side.catalog(cx), connection, schema) else {
        return Vec::new();
    };
    if catalog.schema(&schema).is_some_and(|schema| !schema.loaded) {
        let catalogs = State::global(cx).catalogs.clone();
        catalogs.update(cx, |catalogs, cx| catalogs.want_schema(id, &schema, cx));
    }
    tables(&catalog, &schema)
}

impl Document for RowsPage {
    const KIND: &'static str = "compare.rows";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kept: Kept = serde_json::from_value(saved.state).unwrap_or_default();
        let (now, wanted) = (kept.now.clone(), kept.wanted.clone());
        let now = cx.new(|cx| Side::new("Change", Takes::Schema, now, window, cx));
        let wanted = cx.new(|cx| Side::new("to be like", Takes::Schema, wanted, window, cx));
        for side in [&now, &wanted] {
            cx.subscribe(side, |this, _, _: &SideChanged, cx| {
                this.entries.clear();
                this.kept = Kept::default();
                this.stop(cx);
                this.error = None;
                this.follow(cx);
                cx.emit(DocumentEvent::Changed);
            })
            .detach();
        }
        let grid = cx.new(|cx| {
            TableState::new(DiffRows::new(), window, cx)
                .col_movable(false)
                .col_selectable(false)
                .sortable(false)
        });
        cx.subscribe(&grid, |this, grid, _: &Ticked, cx| {
            let except = grid.read(cx).delegate().except.clone();
            if let Some(entry) = this.entry_mut()
                && let Progress::Done { except: old, .. } = &mut entry.progress
            {
                *old = except;
            }
            cx.notify();
        })
        .detach();
        cx.subscribe(&grid, |_, _, event: &TableEvent, cx| {
            if matches!(event, TableEvent::SelectRow(_) | TableEvent::ClearSelection) {
                cx.notify();
            }
        })
        .detach();
        let catalogs = State::global(cx).catalogs.clone();
        let changes = cx.subscribe(&catalogs, |this, _, _, cx| this.follow(cx));
        let mut this = Self {
            now,
            wanted,
            entries: Vec::new(),
            selected: None,
            choice: kept.choice.clone(),
            options: kept.options.clone(),
            kept,
            comparing: None,
            is_waiting: false,
            preparing: None,
            error: None,
            grid,
            list: ListPlace::new(cx),
            focus: cx.focus_handle(),
            _catalogs: changes,
        };
        this.follow(cx);
        this
    }

    fn save(&self, cx: &App) -> Saved {
        let mut kept = Kept {
            now: self.now.read(cx).chosen(cx),
            wanted: self.wanted.read(cx).chosen(cx),
            choice: self.choice.clone(),
            options: self.options.clone(),
            ..Kept::default()
        };
        if self.entries.is_empty() {
            // Not connected yet, so what was there stays.
            kept.pairs = self.kept.pairs.clone();
            kept.only = self.kept.only.clone();
            kept.off = self.kept.off.clone();
        }
        for entry in &self.entries {
            if entry.by_hand {
                kept.pairs.push(entry.pair.clone());
            }
            if !entry.is_on {
                kept.off.push(entry.pair.now.clone());
            }
        }
        kept.saved()
    }

    fn title(&self, cx: &App) -> SharedString {
        match short_names([&self.now, &self.wanted], cx) {
            Some([now, wanted]) => format!("Rows of {now} ⇄ {wanted}").into(),
            None => "Compare rows".into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::TableProperties
    }

    fn connection(&self) -> Option<Uuid> {
        self.kept.now.connection
    }
}

impl RowsPage {
    fn entry(&self) -> Option<&Entry> {
        let selected = self.selected.as_ref()?;
        self.entries
            .iter()
            .find(|entry| entry.pair.now == *selected)
    }

    fn entry_mut(&mut self) -> Option<&mut Entry> {
        let selected = self.selected.as_ref()?;
        self.entries
            .iter_mut()
            .find(|entry| entry.pair.now == *selected)
    }

    /// Pairs the tables of both schemas again, once they are known.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let mine = tables_of(&self.now.clone(), cx);
        let theirs = tables_of(&self.wanted.clone(), cx);
        self.kept.now = self.now.read(cx).chosen(cx);
        let mut old = std::mem::take(&mut self.entries);
        if mine.is_empty() || theirs.is_empty() {
            // Read again right now, or the connection is closed.
            self.entries = old;
            return cx.notify();
        }
        let is_first = old.is_empty();
        let is_there = |pair: &TablePair| mine.contains(&pair.now) && theirs.contains(&pair.wanted);
        old.retain(|entry| is_there(&entry.pair));
        if is_first {
            let pairs = std::mem::take(&mut self.kept.pairs).into_iter();
            old.extend(pairs.filter(is_there).map(|pair| Entry {
                is_on: true,
                by_hand: true,
                progress: Progress::New,
                pair,
            }));
        }
        for pair in TablePair::by_name(&mine, &theirs) {
            if !old.iter().any(|entry| entry.pair.now == pair.now) {
                old.push(Entry {
                    is_on: true,
                    by_hand: false,
                    progress: Progress::New,
                    pair,
                });
            }
        }
        if is_first {
            let Kept { only, off, .. } = &self.kept;
            for entry in &mut old {
                let is_only = only.is_empty() || only.contains(&entry.pair.now);
                entry.is_on = is_only && !off.contains(&entry.pair.now);
            }
        }
        old.sort_by(|a, b| a.pair.now.cmp(&b.pair.now));
        self.entries = old;
        if self.entry().is_none() {
            let first = self.entries.iter().find(|entry| entry.is_on);
            let first = first.or(self.entries.first());
            self.selected = first.map(|entry| entry.pair.now.clone());
            self.show_rows(cx);
        }
        if self.is_waiting && !self.entries.is_empty() {
            self.compare(None, cx);
        }
        cx.notify();
    }

    /// Whether the tables of both sides have been read.
    fn is_known(&self, cx: &App) -> bool {
        [&self.now, &self.wanted].iter().all(|side| {
            let side = side.read(cx);
            let (catalog, schema) = (side.catalog(cx), side.chosen(cx).schema);
            let (Some(catalog), Some(schema)) = (catalog, schema) else {
                return false;
            };
            catalog.schema(&schema).is_none_or(|schema| schema.loaded)
        })
    }

    /// Shows the differences of the selected table.
    fn show_rows(&mut self, cx: &mut Context<Self>) {
        let (found, except) = match self.entry().map(|entry| &entry.progress) {
            Some(Progress::Done { diff, except }) => {
                (Some((diff.pair.clone(), diff.rows.clone())), except.clone())
            }
            _ => (None, BTreeMap::new()),
        };
        self.grid.update(cx, |grid, cx| {
            let is_other = {
                let old = grid.delegate().pair().map(|pair| pair.now.clone());
                old != found.as_ref().map(|(pair, _)| pair.now.clone())
            };
            let rows = grid.delegate_mut();
            if is_other {
                rows.state = None;
            }
            rows.set(found, except);
            grid.clear_selection(cx);
            grid.refresh(cx);
            cx.notify();
        });
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.comparing = None;
        self.is_waiting = false;
        self.preparing = None;
        for entry in &mut self.entries {
            if matches!(entry.progress, Progress::Waiting | Progress::Reading(_)) {
                entry.progress = Progress::New;
            }
        }
        cx.notify();
    }

    /// Compares all that are ticked, or one.
    pub fn compare(&mut self, only: Option<ObjectName>, cx: &mut Context<Self>) {
        let (now, wanted) = (
            self.now.read(cx).connection(cx),
            self.wanted.read(cx).connection(cx),
        );
        let (Some(now), Some(wanted)) = (now, wanted) else {
            self.error = Some("Choose a connection for each side.".into());
            return cx.notify();
        };
        self.stop(cx);
        self.error = None;
        let mut pairs = Vec::new();
        for entry in &mut self.entries {
            let is_wanted = match &only {
                Some(only) => entry.pair.now == *only,
                None => entry.is_on,
            };
            if is_wanted {
                entry.progress = Progress::Waiting;
                pairs.push(entry.pair.clone());
            }
        }
        self.show_rows(cx);
        if self.entries.is_empty() && !self.is_known(cx) {
            // A tab from before a restart, for example.
            self.is_waiting = true;
            for side in [&self.now, &self.wanted] {
                side.update(cx, |side, cx| side.connect(cx));
            }
            return cx.notify();
        }
        if pairs.is_empty() {
            self.error = Some(match self.entries.is_empty() {
                true => "These schemas have no tables with the same names.".into(),
                false => "Tick at least one table.".into(),
            });
            return cx.notify();
        }
        self.comparing = Some(cx.spawn(async move |this, cx| {
            let result = compare(&this, (now, wanted), pairs, cx).await;
            let _ = this.update(cx, |this, cx| {
                this.stop(cx);
                if let Err(error) = result {
                    this.error = Some(error.message.into());
                }
            });
        }));
        cx.notify();
    }

    fn heard(&mut self, table: &ObjectName, news: News, cx: &mut Context<Self>) {
        let mut entries = self.entries.iter_mut();
        let Some(entry) = entries.find(|entry| entry.pair.now == *table) else {
            return;
        };
        let is_over = matches!(news, News::Compared(_));
        entry.progress = match news {
            News::Reading(rows) => Progress::Reading(rows),
            News::Compared(Ok(diff)) => Progress::Done {
                diff,
                except: BTreeMap::new(),
            },
            News::Compared(Err(error)) => Progress::Failed(error),
        };
        if is_over && self.selected.as_ref() == Some(table) {
            self.show_rows(cx);
        }
        cx.notify();
    }

    /// The chosen differences of the ticked tables.
    fn sync(&self, cx: &App) -> Sync {
        let entries = self.entries.iter().filter(|entry| entry.is_on);
        let tables = entries.filter_map(|entry| match &entry.progress {
            Progress::Done { diff, except } if !diff.is_same() => Some(TableSync {
                diff: (**diff).clone(),
                choice: RowChoice {
                    except: except.keys().copied().collect::<BTreeSet<_>>(),
                    ..self.choice.clone()
                },
            }),
            _ => None,
        });
        Sync {
            tables: tables.collect(),
            options: self.options(cx),
        }
    }

    /// Whether the side that changes can keep triggers from running.
    fn pauses_triggers(&self, cx: &App) -> bool {
        let connections = State::global(cx).connections.read(cx);
        let now = self.now.read(cx).connection(cx);
        let driver = now
            .and_then(|id| connections.profile(id))
            .and_then(|profile| driver::by_id(&profile.params.driver));
        driver
            .and_then(|driver| driver.dialect().rows())
            .is_some_and(|rows| rows.pauses_triggers())
    }

    /// Without what the database can't do, as another one may have been chosen
    /// since.
    fn options(&self, cx: &App) -> SyncOptions {
        SyncOptions {
            without_triggers: self.options.without_triggers && self.pauses_triggers(cx),
            ..self.options.clone()
        }
    }

    /// How many rows would be added, changed, and deleted.
    pub fn counts(&self) -> [u64; 3] {
        let entries = self.entries.iter().filter(|entry| entry.is_on);
        RowState::ALL.map(|state| entries.clone().map(|entry| entry.count(state)).sum())
    }

    /// Shows what would run, and runs it after a yes.
    pub fn run(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.now.read(cx).connection(cx) else {
            return;
        };
        let sync = self.sync(cx);
        let counts = self.counts();
        let place = self.now.read(cx).name(cx);
        self.preparing = Some(cx.spawn(async move |this, cx| {
            let asked = sync.clone();
            let prepared = async {
                let connection = load::open(id, cx).await?;
                let work = Running::start(move |control: &Control| {
                    let sql = asked.statements(connection.dialect())?;
                    let triggers = match asked.options.without_triggers {
                        true => Vec::new(),
                        false => asked.triggers(&connection, control)?,
                    };
                    let is_final = asked.final_tables(&connection, control)?;
                    Ok((sql.join(";\n"), triggers, is_final))
                });
                work.result().await
            }
            .await;
            let _ = this.update(cx, |this, cx| {
                this.preparing = None;
                cx.notify();
                let (sql, triggers, is_final) = match prepared {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        this.error = Some(error.message.into());
                        return;
                    }
                };
                let page = cx.weak_entity();
                let question = this.question(id, &place, counts, triggers, is_final, sql.clone());
                let agreed = move |seen: bool, cx: &mut App| {
                    let (sync, page) = (sync.clone(), page.clone());
                    run::run_prepared(
                        format!("Change rows of {place}"),
                        id,
                        (sql.clone(), seen),
                        move |connection| {
                            Running::start(move |control| Ok(told(sync.run(&connection, control)?)))
                        },
                        move |_, cx| {
                            // Even after an error, somebody may have changed
                            // these rows since.
                            let _ = page.update(cx, |this, cx| this.compare(None, cx));
                        },
                        cx,
                    );
                };
                review(question, agreed, cx);
            });
        }));
        cx.notify();
    }

    fn question(
        &self,
        connection: Uuid,
        place: &str,
        counts: [u64; 3],
        triggers: Vec<String>,
        is_final: Vec<String>,
        sql: String,
    ) -> Review {
        let mut lines = Vec::new();
        for (state, count) in RowState::ALL.into_iter().zip(counts) {
            if !self.choice.has(state) || count == 0 {
                continue;
            }
            let what = match state {
                RowState::Missing => "added",
                RowState::Different => "changed",
                RowState::Extra => "deleted",
            };
            let is_delete = state == RowState::Extra;
            let rows = ui::count(count as usize, "row is", "rows are");
            lines.push((is_delete, format!("{rows} {what}.").into()));
        }
        lines.push((
            false,
            "All of it in one transaction: if anything fails, nothing changes. A row that \
             somebody has changed in the meantime also stops it."
                .into(),
        ));
        if !is_final.is_empty() {
            let text = format!(
                "But for these tables, which can't take anything back: {}.",
                is_final.join(", ")
            );
            lines.push((true, text.into()));
        }
        if self.options.may_cascade && self.choice.delete && counts[2] > 0 {
            let text = "Rows of other tables that refer to the deleted ones may be deleted or \
                        changed as well.";
            lines.push((true, text.into()));
        }
        if !triggers.is_empty() {
            lines.push((
                true,
                format!("These triggers run, too: {}.", triggers.join(", ")).into(),
            ));
        }
        Review {
            title: format!("Change rows of {place}?").into(),
            ok: "Run",
            is_serious: self.choice.delete && counts[2] > 0,
            connection,
            lines,
            sql,
        }
    }

    fn save_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.now.read(cx).connection(cx) else {
            return;
        };
        let sync = self.sync(cx);
        let ask = AskFile {
            title: "Save the script".into(),
            name: format!("rows-{}.sql", ui::today()),
            note: "It makes the ticked differences, with the values as they were when they were \
                   compared. Nothing runs now.",
            extra: None,
            can_repeat: false,
            save: Rc::new(move |saving, cx| {
                let sync = sync.clone();
                // It only writes a file, so there is nothing to agree to.
                run::run_prepared(
                    "Save the script",
                    id,
                    (String::new(), true),
                    move |connection| {
                        Running::start(move |control| {
                            sync.export(&connection, &saving.path, saving.if_exists, control)?;
                            Ok(Report {
                                summary: format!("Saved to {}", saving.path.display()),
                                files: vec![saving.path.clone()],
                                ..Report::default()
                            })
                        })
                    },
                    |_, _| {},
                    cx,
                );
            }),
        };
        ask_file(ask, window, cx);
    }

    /// The same as a job, and the connection that it changes.
    pub fn job(&self, makes_changes: bool, cx: &App) -> Option<(Uuid, Job)> {
        let now = self.now.read(cx).connection(cx)?;
        let wanted = self.wanted.read(cx).connection(cx)?;
        let entries = self.entries.iter().filter(|entry| entry.is_on);
        let job = SyncRows {
            from: Other::new(wanted, connection_name(wanted, cx)),
            tables: entries.map(|entry| entry.pair.clone()).collect(),
            choice: self.choice.clone(),
            options: self.options(cx),
            then: match makes_changes {
                true => Then::Run,
                false => Then::Report,
            },
        };
        Some((now, Job::SyncRows(job)))
    }

    fn schedule(&self, makes_changes: bool, cx: &mut App) {
        if let Some((connection, job)) = self.job(makes_changes, cx) {
            schedule::add(connection, job, cx);
        }
    }

    fn swap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (now, wanted) = (
            self.now.read(cx).chosen(cx),
            self.wanted.read(cx).chosen(cx),
        );
        self.now.update(cx, |side, cx| side.set(wanted, window, cx));
        self.wanted.update(cx, |side, cx| side.set(now, window, cx));
    }

    /// Asks which tables and columns belong together.
    fn pair(&mut self, is_new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let catalogs = (
            self.now.read(cx).catalog(cx),
            self.wanted.read(cx).catalog(cx),
        );
        let (Some(mine), Some(theirs)) = catalogs else {
            self.error = Some("Connect both sides first.".into());
            return cx.notify();
        };
        let mut own = tables_of(&self.now.clone(), cx);
        let others = tables_of(&self.wanted.clone(), cx);
        if is_new {
            own.retain(|table| !self.entries.iter().any(|entry| entry.pair.now == *table));
        }
        if own.is_empty() || others.is_empty() {
            self.error = Some("All tables have a partner already.".into());
            return cx.notify();
        }
        let pair = self.entry().filter(|_| !is_new);
        let pair = pair.map(|entry| entry.pair.clone());
        let page = cx.weak_entity();
        pair::show(
            pair,
            (mine, theirs),
            (own, others),
            move |pair, cx| {
                let _ = page.update(cx, |this, cx| this.use_pair(pair, cx));
            },
            window,
            cx,
        );
    }

    pub fn use_pair(&mut self, pair: TablePair, cx: &mut Context<Self>) {
        let table = pair.now.clone();
        self.entries.retain(|entry| entry.pair.now != table);
        self.entries.push(Entry {
            pair,
            is_on: true,
            by_hand: true,
            progress: Progress::New,
        });
        self.entries.sort_by(|a, b| a.pair.now.cmp(&b.pair.now));
        self.selected = Some(table.clone());
        cx.emit(DocumentEvent::Changed);
        self.compare(Some(table), cx);
    }
}

fn told(done: Synced) -> Report {
    Report {
        summary: format!(
            "{} added, {} changed, {} deleted",
            ui::grouped(done.inserted as usize),
            ui::grouped(done.updated as usize),
            ui::grouped(done.deleted as usize),
        ),
        notes: done.notes,
        ..Report::default()
    }
}

async fn compare(
    page: &WeakEntity<RowsPage>,
    (now, wanted): (Uuid, Uuid),
    pairs: Vec<TablePair>,
    cx: &mut AsyncApp,
) -> Result<(), JobError> {
    let now = load::open(now, cx).await?;
    let wanted = load::open(wanted, cx).await?;
    let (tell, told) = async_channel::unbounded();
    let work = Running::start(move |control: &Control| {
        let mut comparison = Comparison::new(&now, &wanted);
        for pair in pairs {
            let _ = tell.try_send((pair.now.clone(), None));
            let result = match comparison.compare(&pair, control) {
                Ok(diff) => Ok(Box::new(diff)),
                Err(error) if error.kind == ErrorKind::Cancelled => return Err(error),
                Err(error) => {
                    // Its transaction may be broken now.
                    comparison = Comparison::new(&now, &wanted);
                    Err(SharedString::from(error.message))
                }
            };
            let _ = tell.try_send((pair.now, Some(result)));
        }
        Ok(())
    });
    // Both come from the same thread, so a table is announced before its rows
    // are counted.
    let current = std::cell::RefCell::new(None);
    let listen = |cx: &mut AsyncApp| {
        while let Ok((table, result)) = told.try_recv() {
            *current.borrow_mut() = result.is_none().then(|| table.clone());
            let news = match result {
                Some(result) => News::Compared(result),
                None => News::Reading(0),
            };
            let _ = page.update(cx, |this, cx| this.heard(&table, news, cx));
        }
    };
    let mut running = work;
    while let Some(progress) = running.progress().await {
        listen(cx);
        let table = current.borrow().clone();
        if let Some(table) = table.filter(|table| progress.step == table.to_string()) {
            let news = News::Reading(progress.rows);
            let _ = page.update(cx, |this, cx| this.heard(&table, news, cx));
        }
    }
    listen(cx);
    running.result().await
}

impl TableList for RowsPage {
    const VERB: &'static str = "Compare";

    fn place(&self) -> &ListPlace {
        &self.list
    }

    fn count(&self) -> usize {
        self.entries.len()
    }

    fn label(&self, ix: usize) -> String {
        let pair = &self.entries[ix].pair;
        match pair.now.name == pair.wanted.name {
            true => pair.now.name.clone(),
            false => format!("{} ⇄ {}", pair.now.name, pair.wanted.name),
        }
    }

    fn is_on(&self, ix: usize) -> bool {
        self.entries[ix].is_on
    }

    fn selected_ix(&self) -> Option<usize> {
        let mut entries = self.entries.iter();
        entries.position(|entry| Some(&entry.pair.now) == self.selected.as_ref())
    }

    fn news(&self, ix: usize, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let news = h_flex().flex_shrink_0().gap_2().text_xs();
        let news = match &self.entries[ix].progress {
            Progress::New => news,
            Progress::Waiting => news.text_color(muted).child("Waiting"),
            Progress::Reading(rows) => news
                .text_color(muted)
                .child(Spinner::new().xsmall())
                .child(ui::count(*rows as usize, "row", "rows")),
            Progress::Failed(_) => news.child(
                Icon::new(IconName::CircleX)
                    .xsmall()
                    .text_color(theme.danger),
            ),
            Progress::Done { diff, .. } if diff.is_same() => news.text_color(muted).child("= Same"),
            Progress::Done { diff, .. } => {
                let counts = RowState::ALL.map(|state| (state, diff.rows.count(Some(state))));
                let counts = counts.into_iter().filter(|(_, count)| *count > 0);
                news.children(counts.map(|(state, count)| {
                    let state = as_state(state);
                    let count = ui::grouped(count as usize);
                    div()
                        .text_color(state_color(state, cx))
                        .child(format!("{}{count}", state_sign(state)))
                }))
            }
        };
        news.into_any_element()
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let table = &self.entries[ix].pair.now;
        if self.selected.as_ref() != Some(table) {
            self.selected = Some(table.clone());
            self.show_rows(cx);
        }
        cx.notify();
    }

    fn tick(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.entries[ix].is_on ^= true;
        cx.emit(DocumentEvent::Changed);
        cx.notify();
    }
}

impl RowsPage {
    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_busy = self.comparing.is_some();
        h_flex()
            .flex_shrink_0()
            .p_3()
            .gap_3()
            .items_start()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(self.now.clone())
                    .child(self.wanted.clone()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("swap")
                            .icon(IconName::ArrowUpDown)
                            .small()
                            .ghost()
                            .tooltip("Swap both sides")
                            .disabled(is_busy)
                            .on_click(cx.listener(|this, _, window, cx| this.swap(window, cx))),
                    )
                    .child(match is_busy {
                        true => Button::new("stop")
                            .label("Stop")
                            .small()
                            .outline()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.stop(cx);
                                this.show_rows(cx);
                            })),
                        false => Button::new("compare")
                            .label("Compare")
                            .small()
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.compare(None, cx))),
                    }),
            )
    }

    fn table_list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let border = cx.theme().border;
        let are_all_on = self.entries.iter().all(|entry| entry.is_on);
        let sides = [&self.now, &self.wanted].map(|side| side.read(cx).catalog(cx).is_some());
        let nothing = match sides {
            [true, true] => "These schemas have no tables with the same names.",
            _ => "The tables appear here once both sides are connected.",
        };
        v_flex()
            .size_full()
            .child(table_list(self, nothing, cx))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .p_1()
                    .gap_1()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        Button::new("all")
                            .label(if are_all_on { "Tick none" } else { "Tick all" })
                            .small()
                            .ghost()
                            .disabled(self.entries.is_empty())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                for entry in &mut this.entries {
                                    entry.is_on = !are_all_on;
                                }
                                cx.emit(DocumentEvent::Changed);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("add-pair")
                            .label("Pair two tables…")
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pair(true, window, cx);
                            })),
                    ),
            )
    }

    /// Space ticks the selected row.
    fn on_grid_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "space" || event.keystroke.modifiers.modified() {
            return;
        }
        self.grid.update(cx, |grid, cx| {
            if let Some(ix) = grid.selected_row() {
                grid.delegate_mut().tick(ix);
                cx.emit(Ticked);
                cx.notify();
            }
        });
        cx.stop_propagation();
    }

    /// The values of the selected row, one below the other.
    fn values(&self, cx: &App) -> Option<AnyElement> {
        const LONGEST: usize = 5_000;
        let grid = self.grid.read(cx);
        let rows = grid.delegate();
        let (_, row) = rows.row(grid.selected_row()?)?;
        let pair = rows.pair()?;
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let value = |values: &[Option<Stored>], ix: usize, side: usize, color: Option<Hsla>| {
            let kind = row.kinds(ix).and_then(|kinds| kinds[side]);
            let cell = div().flex_1().flex_basis(px(0.)).min_w_0().px_2().py_1();
            let Some(value) = values.get(ix) else {
                return cell;
            };
            let text = value
                .as_ref()
                .map(|text| match text.char_indices().nth(LONGEST) {
                    Some((end, _)) => format!("{}…", &text[..end]),
                    None => text.text.clone(),
                });
            let text = text.map(|text| match kind {
                Some(kind) => format!("{text} ({kind})"),
                None => text,
            });
            cell.when_some(color, |cell, color| cell.bg(color.opacity(0.14)))
                .when(text.is_none(), |cell| cell.italic().text_color(muted))
                .child(text.unwrap_or("NULL".into()))
        };
        let lines = pair.columns.iter().enumerate().map(|(ix, column)| {
            let is_changed = row.changed.get(ix) == Some(&true);
            let name = match column.now == column.wanted {
                true => column.now.clone(),
                false => format!("{} ⇄ {}", column.now, column.wanted),
            };
            h_flex()
                .items_start()
                .border_b_1()
                .border_color(border)
                .child(
                    div()
                        .w(px(180.))
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .truncate()
                        .text_color(muted)
                        .child(name),
                )
                .child(value(&row.now, ix, 0, is_changed.then_some(theme.danger)))
                .child(value(
                    &row.wanted,
                    ix,
                    1,
                    is_changed.then_some(theme.success),
                ))
        });
        let title = |text: String, is_there: bool| {
            let text = match is_there {
                true => text,
                false => format!("{text} has no such row"),
            };
            div()
                .flex_1()
                .flex_basis(px(0.))
                .min_w_0()
                .truncate()
                .px_2()
                .py_1()
                .child(text)
        };
        let head = h_flex()
            .flex_shrink_0()
            .text_sm()
            .border_b_1()
            .border_color(border)
            .child(div().w(px(180.)).flex_shrink_0())
            .child(title(self.now.read(cx).name(cx), !row.now.is_empty()))
            .child(title(self.wanted.read(cx).name(cx), !row.wanted.is_empty()));
        Some(
            v_flex()
                .size_full()
                .child(head)
                .child(
                    v_flex()
                        .id("values")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .children(lines),
                )
                .into_any_element(),
        )
    }

    fn details(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let middle = || {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .text_center()
                .text_color(muted)
        };
        let Some(entry) = self.entry() else {
            return middle()
                .child(div().max_w(px(480.)).child(
                    "Compares the rows of tables with the same names, also of different kinds of \
                     databases, and makes the first ones like the second. Values are compared by \
                     what they mean, not by how they are written.",
                ))
                .into_any_element();
        };
        let columns = Button::new("columns")
            .label("Columns…")
            .small()
            .ghost()
            .tooltip("Say which columns are the key, and which are compared")
            .on_click(cx.listener(|this, _, window, cx| this.pair(false, window, cx)));
        let diff = match &entry.progress {
            Progress::Done { diff, .. } => diff,
            Progress::Failed(error) => {
                return middle()
                    .child(Icon::new(IconName::CircleX).text_color(theme.danger))
                    .child(div().max_w(px(560.)).child(error.clone()))
                    .child(columns.outline())
                    .into_any_element();
            }
            Progress::New => {
                return middle()
                    .child(format!("{} isn't compared yet.", entry.pair.now.name))
                    .child(columns.outline())
                    .into_any_element();
            }
            Progress::Waiting => return middle().child("Waiting").into_any_element(),
            Progress::Reading(rows) => {
                return middle()
                    .child(Spinner::new())
                    .child(ui::count(*rows as usize, "row", "rows"))
                    .into_any_element();
            }
        };
        let shown = self.grid.read(cx).delegate().state;
        let chip = |state: Option<RowState>, name: &'static str| {
            let count = diff.rows.count(state) as usize;
            Button::new(name)
                .small()
                .ghost()
                .selected(shown == state)
                .accessibility_label(name)
                .child(
                    h_flex()
                        .gap_1()
                        .children(state.map(|state| {
                            let state = as_state(state);
                            div()
                                .text_color(state_color(state, cx))
                                .child(state_sign(state))
                        }))
                        .child(name)
                        .child(div().text_color(muted).child(ui::grouped(count))),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.grid.update(cx, |grid, cx| {
                        grid.delegate_mut().show(state);
                        grid.clear_selection(cx);
                        grid.refresh(cx);
                        cx.notify();
                    });
                    cx.notify();
                }))
        };
        let same = format!("{} the same", ui::count(diff.same as usize, "row", "rows"));
        let bar = h_flex()
            .flex_shrink_0()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .child(chip(None, "All"))
            .child(chip(Some(RowState::Missing), "Only there"))
            .child(chip(Some(RowState::Different), "Different"))
            .child(chip(Some(RowState::Extra), "Only here"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .px_2()
                    .text_right()
                    .text_sm()
                    .text_color(muted)
                    .child(same),
            )
            .child(columns);
        let notes = diff.notes();
        let notes = (!notes.is_empty()).then(|| {
            v_flex()
                .id("notes")
                .flex_shrink_0()
                .max_h(px(84.))
                .overflow_y_scroll()
                .px_3()
                .py_1p5()
                .gap_0p5()
                .text_sm()
                .text_color(muted)
                .border_b_1()
                .border_color(border)
                .children(notes)
        });
        let table = DataTable::new(&self.grid)
            .small()
            .bordered(false)
            .accessibility_label("Rows that differ");
        let values = self.values(cx).unwrap_or_else(|| {
            middle()
                .text_sm()
                .child("Select a row to see all of its values.")
                .into_any_element()
        });
        v_flex()
            .size_full()
            .child(bar)
            .children(notes)
            .child(
                div().flex_1().min_h_0().child(
                    v_resizable("row-panels")
                        .child(
                            resizable_panel().child(
                                div()
                                    .size_full()
                                    .on_key_down(cx.listener(Self::on_grid_key))
                                    .child(table),
                            ),
                        )
                        .child(resizable_panel().size(px(190.)).child(values)),
                ),
            )
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let counts = self.counts();
        let has_result = self.entries.iter().any(|entry| entry.diff().is_some());
        let is_busy = self.comparing.is_some() || self.preparing.is_some();
        let chosen = RowState::ALL.into_iter().zip(counts);
        let chosen: u64 = chosen
            .filter(|(state, _)| self.choice.has(*state))
            .map(|(_, count)| count)
            .sum();
        let is_ready = chosen > 0 && !is_busy;
        let switches = [
            ("add", "Add", RowState::Missing),
            ("change", "Change", RowState::Different),
            ("delete", "Delete", RowState::Extra),
        ];
        let switches = switches
            .into_iter()
            .zip(counts)
            .map(|((id, name, state), count)| {
                let label = match has_result {
                    true => format!("{name} {}", ui::grouped(count as usize)),
                    false => name.to_owned(),
                };
                Checkbox::new(id)
                    .accessibility_label(format!("{name} rows"))
                    .label(label)
                    .checked(self.choice.has(state))
                    .on_click(cx.listener(move |this, on, _, cx| {
                        match state {
                            RowState::Missing => this.choice.insert = *on,
                            RowState::Different => this.choice.update = *on,
                            RowState::Extra => this.choice.delete = *on,
                        }
                        cx.emit(DocumentEvent::Changed);
                        cx.notify();
                    }))
            });
        let switches: Vec<_> = switches.collect();
        let options = self.options.clone();
        let pauses_triggers = self.pauses_triggers(cx);
        let (page, scheduled) = (cx.weak_entity(), cx.weak_entity());
        h_flex()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_4()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(switches)
            .child(
                Button::new("options")
                    .label("Options")
                    .small()
                    .ghost()
                    .dropdown_caret(true)
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                        let (cascade, triggers) = (page.clone(), page.clone());
                        menu.item(
                            PopupMenuItem::new("Rows that refer to deleted ones may go, too")
                                .checked(options.may_cascade)
                                .on_click(move |_, _, cx| {
                                    let _ = cascade.update(cx, |this, cx| {
                                        this.options.may_cascade ^= true;
                                        cx.emit(DocumentEvent::Changed);
                                        cx.notify();
                                    });
                                }),
                        )
                        .when(pauses_triggers, |menu| {
                            menu.item(
                                PopupMenuItem::new("Keep triggers from running")
                                    .checked(options.without_triggers)
                                    .on_click(move |_, _, cx| {
                                        let _ = triggers.update(cx, |this, cx| {
                                            this.options.without_triggers ^= true;
                                            cx.emit(DocumentEvent::Changed);
                                            cx.notify();
                                        });
                                    }),
                            )
                        })
                    }),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .gap_2()
                    .children(self.preparing.is_some().then(|| Spinner::new().small()))
                    .child(
                        Button::new("schedule")
                            .label("Schedule…")
                            .small()
                            .outline()
                            .disabled(!self.entries.iter().any(|entry| entry.is_on))
                            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                                let (look, make) = (scheduled.clone(), scheduled.clone());
                                menu.item(PopupMenuItem::new("Look for differences").on_click(
                                    move |_, _, cx| {
                                        let _ =
                                            look.update(cx, |this, cx| this.schedule(false, cx));
                                    },
                                ))
                                .item(
                                    PopupMenuItem::new("Make what is chosen here").on_click(
                                        move |_, _, cx| {
                                            let _ =
                                                make.update(cx, |this, cx| this.schedule(true, cx));
                                        },
                                    ),
                                )
                            }),
                    )
                    .child(
                        Button::new("save-script")
                            .label("Save script…")
                            .small()
                            .outline()
                            .disabled(!is_ready)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_script(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("run")
                            .label("Run…")
                            .small()
                            .primary()
                            .disabled(!is_ready)
                            .on_click(cx.listener(|this, _, _, cx| this.run(cx))),
                    ),
            )
    }
}

impl Focusable for RowsPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        match self.entries.is_empty() {
            true => self.focus.clone(),
            false => self.list.focus.clone(),
        }
    }
}

impl Render for RowsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .key_context("Compare")
            .track_focus(&self.focus)
            .child(self.header(cx))
            .children(self.error.clone().map(|e| ui::banner(e, true, cx)))
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("rows-panels")
                        .child(resizable_panel().size(px(320.)).child(self.table_list(cx)))
                        .child(resizable_panel().child(self.details(cx))),
                ),
            )
            .child(self.footer(cx))
    }
}

#[cfg(test)]
impl RowsPage {
    pub fn names(&self) -> Vec<&str> {
        let entries = self.entries.iter();
        entries.map(|entry| &*entry.pair.now.name).collect()
    }

    pub fn is_comparing(&self) -> bool {
        self.comparing.is_some()
    }

    fn named(&mut self, name: &str) -> &mut Entry {
        let mut entries = self.entries.iter_mut();
        entries.find(|entry| entry.pair.now.name == name).unwrap()
    }

    pub fn problem_of(&self, name: &str) -> Option<&SharedString> {
        let mut entries = self.entries.iter();
        match &entries.find(|entry| entry.pair.now.name == name)?.progress {
            Progress::Failed(error) => Some(error),
            _ => None,
        }
    }

    pub fn switch_off(&mut self, name: &str, cx: &mut Context<Self>) {
        self.named(name).is_on = false;
        cx.notify();
    }

    /// Takes the tick from the row at a position among those of a state.
    pub fn leave_out(&mut self, name: &str, state: RowState, ix: u64, cx: &mut Context<Self>) {
        if let Progress::Done { diff, except } = &mut self.named(name).progress {
            let rows = diff.rows.read(Some(state), ix, 1).unwrap();
            except.insert(rows[0].0, state);
        }
        cx.notify();
    }
}
