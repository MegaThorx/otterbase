//! Sending changes to the server, and reading values that were cut.

use std::{collections::BTreeMap, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        button::ButtonVariants as _,
        dialog::{DialogAction, DialogClose, DialogFooter},
        h_flex,
        input::{Editor, EditorState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Environment, QueryError, Stored,
    data::{self, Change, ConflictKind, EditTarget, Known, NewValue, SaveError, SavedRow},
};

use super::{GridEvent, GridView, Source, Worker, delegate::preview, edits::RowId, model::Model};
use crate::{guard, state::State, ui};

/// More statements than anybody reads.
const PREVIEWED: usize = 500;

/// More values than should be fetched one by one.
const MAX_WHOLE_VALUES: usize = 2_000;

/// Larger pictures are only loaded if the user asks for it.
const MAX_PICTURE: usize = 5 << 20;
const PICTURE_AFTER: Duration = Duration::from_millis(150);

/// The changes in the order they are made, each with its row.
pub(super) struct Plan {
    target: EditTarget,
    changes: Vec<Change>,
    rows: Vec<RowId>,
}

/// Values as they were read, for the columns of a table.
fn known(model: &Model, source: &Source, row: u32, columns: &[usize]) -> Known {
    columns
        .iter()
        .filter(|column| !model.is_cut_originally(row, **column))
        .filter_map(|column| {
            let name = source.columns.get(*column)?.clone()?;
            Some((name, model.stored(row, *column)))
        })
        .collect()
}

pub(super) fn plan(model: &Model, source: &Source) -> Result<Plan, SharedString> {
    let target = source.target.clone()?;
    let edits = &model.edits;
    let all: Vec<_> = (0..model.columns.len()).collect();
    let locator = source.locator();
    let locate = |row: u32| -> Known {
        locator
            .iter()
            .map(|(name, column)| (name.clone(), model.stored(row, *column)))
            .collect()
    };
    let named = |values: &BTreeMap<usize, NewValue>| -> Vec<(String, NewValue)> {
        let values = values.iter();
        values
            .filter_map(|(column, value)| {
                Some((source.columns.get(*column)?.clone()?, value.clone()))
            })
            .collect()
    };
    let mut plan = Plan {
        target,
        changes: Vec::new(),
        rows: Vec::new(),
    };
    // Deleting comes first, because a new row may take the place of an old.
    for row in edits.deleted() {
        plan.rows.push(RowId::Read(row));
        plan.changes.push(Change::Delete {
            row: locate(row),
            compared: known(model, source, row, &all),
        });
    }
    for (row, values) in edits.changed() {
        let changed: Vec<_> = values.keys().copied().collect();
        // An address alone could belong to another row by now.
        let compared = match source.is_by_address() {
            true => &all,
            false => &changed,
        };
        plan.rows.push(RowId::Read(row));
        plan.changes.push(Change::Update {
            row: locate(row),
            compared: known(model, source, row, compared),
            set: named(values),
        });
    }
    for row in edits.new_rows() {
        plan.rows.push(RowId::New(row.id));
        plan.changes.push(Change::Insert {
            values: named(&row.values),
        });
    }
    Ok(plan)
}

impl GridView {
    fn plan(&self, cx: &App) -> Result<Plan, SharedString> {
        match &self.source {
            Some(source) => plan(self.model(cx), source),
            None => Err("The table behind these rows isn't known yet.".into()),
        }
    }

    /// Why nothing can be sent right now.
    fn why_not_now(&self) -> Option<SharedString> {
        self.work
            .is_some()
            .then(|| "Wait until this is done.".into())
    }

    /// Says what is being done, and has the session of the rows freed for it.
    fn need_session(&mut self, what: &'static str, cx: &mut Context<Self>) {
        // Rows that would come later hold it up. They are given up, but the
        // server may take a while to get through them.
        let is_same = |source: &Source| matches!(source.worker, Worker::Same(_));
        let waits =
            self.source.as_ref().is_some_and(is_same) && self.grid(cx).is_waiting_for_more();
        if let Some((label, _)) = &mut self.work {
            *label = match waits {
                true => format!("{what} Waiting for the query to end.").into(),
                false => what.into(),
            };
        }
        cx.emit(GridEvent::NeedsSession);
        cx.notify();
    }

    /// Shows the SQL that saving would run.
    pub fn preview_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let plan = match self.plan(cx) {
            Ok(plan) if !plan.changes.is_empty() => plan,
            Ok(_) => return self.refuse("There is nothing to save.", cx),
            Err(why) => return self.refuse(why, cx),
        };
        let Some(dialect) = self.source.as_ref().map(|source| source.dialect) else {
            return;
        };
        let count = plan.changes.len();
        let shown = &plan.changes[..count.min(PREVIEWED)];
        let sql = plan.target.script(shown, dialect);
        let environment = self.environment(cx);
        let is_production = environment == Some(Environment::Production);
        // What saving compares with, so that nothing else goes unasked.
        let seen = (count <= PREVIEWED).then(|| SharedString::from(sql.clone()));
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .default_value(sql)
        });
        let this = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let (saved, seen) = (this.clone(), seen.clone());
            let hint = match count > PREVIEWED {
                true => format!(
                    "The first {PREVIEWED} of {}.",
                    ui::count(count, "statement", "statements")
                ),
                false => "All of it is saved, or nothing. Each statement has to find exactly \
                          one row."
                    .into(),
            };
            dialog
                .title("Changes to save")
                .w(px(760.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(hint),
                        )
                        .children(
                            environment
                                .and_then(|environment| ui::environment_tag(environment, cx))
                                .map(|tag| {
                                    // In a line of its own, or it would be as wide as the dialog.
                                    h_flex().child(tag)
                                }),
                        )
                        .child(
                            div()
                                .h(px(380.))
                                .border_1()
                                .border_color(cx.theme().border)
                                .rounded(cx.theme().radius)
                                .overflow_hidden()
                                .child(
                                    Editor::new(&editor)
                                        .readonly(true)
                                        .bordered(false)
                                        .h(relative(1.))
                                        .aria_label("SQL"),
                                ),
                        ),
                )
                .footer(match is_production {
                    true => DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(
                            DialogAction::new()
                                .child(ui::button("ok").label("Save to production").danger()),
                        ),
                    false => ui::dialog_footer("Save"),
                })
                .on_ok(move |_, window, cx| {
                    let seen = seen.clone();
                    let _ = saved.update(cx, |this, cx| this.save_seen(seen, window, cx));
                    true
                })
        });
    }

    /// What the connection of the rows is used for.
    fn environment(&self, cx: &App) -> Option<Environment> {
        let connection = self.source.as_ref()?.worker.connection();
        let connections = State::global(cx).connections.read(cx);
        Some(connections.profile(connection)?.environment)
    }

    /// Saves every change in one transaction.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_seen(None, window, cx);
    }

    /// `seen` is the SQL that the user has just read and agreed to.
    fn save_seen(
        &mut self,
        seen: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_changes(cx) {
            return;
        }
        if let Some(why) = self.why_not_now() {
            return self.refuse(why, cx);
        }
        // An address is no proof by itself, so nothing may be left out of the
        // comparison.
        let by_address = self.source.as_ref().is_some_and(Source::is_by_address);
        let model = self.model(cx);
        let changed = model.edits.changed().into_iter().map(|(row, _)| row);
        let cut: Vec<_> = changed
            .chain(model.edits.deleted())
            .filter(|_| by_address)
            .flat_map(|row| {
                let columns = 0..model.columns.len();
                let cut = columns.filter(move |column| model.is_cut_originally(row, *column));
                cut.map(move |column| (RowId::Read(row), column))
            })
            .collect();
        self.with_whole_values(cut, window, cx, move |this, _, cx| {
            this.write(seen, cx);
        });
    }

    /// The only place in the app that sends changed rows, after asking the user
    /// where that is needed.
    fn write(&mut self, seen: Option<SharedString>, cx: &mut Context<Self>) {
        let (plan, source) = match (self.plan(cx), self.source.clone()) {
            (Ok(plan), Some(source)) => (plan, source),
            (Err(why), _) => return self.refuse(why, cx),
            _ => return,
        };
        self.problem = None;
        self.conflicts.clear();
        self.change_grid(cx, |grid| grid.failed.clear());
        let work = cx.spawn(async move |this, cx| {
            let Plan {
                target,
                changes,
                rows,
            } = plan;
            let dialect = source.dialect;
            let script = cx.background_spawn(async move {
                let sql = target.script(&changes, dialect);
                (sql, target, changes)
            });
            let (sql, target, changes) = script.await;
            let connection = source.worker.connection();
            let allowed = cx.update(|cx| match seen.is_some_and(|seen| seen == sql) {
                true => guard::allows_seen(connection, &sql, cx),
                false => guard::allows(connection, &sql, cx),
            });
            let is_allowed = allowed.await;
            let _ = this.update(cx, |this, cx| match is_allowed {
                true => this.need_session("Saving…", cx),
                false => {
                    this.work = None;
                    this.set_status("Nothing was saved. Your changes are still here.", false, cx);
                }
            });
            if !is_allowed {
                return;
            }
            let ready: Result<_, String> = async {
                let settings = match &source.worker {
                    Worker::Own(_) => source.settings.clone(),
                    Worker::Same(_) => Some(Self::settings(&this, cx).await?),
                };
                // Only now, as the tab may let go of it meanwhile.
                let session = source.worker.session().await?;
                Ok((session, settings))
            }
            .await;
            let result = match ready {
                Ok((session, settings)) => {
                    let expressions = source.expressions.clone();
                    let begin = source.worker.begin();
                    data::save(&session, &target, changes, expressions, settings, begin).await
                }
                Err(message) => Err(SaveError::Failed {
                    change: None,
                    error: QueryError::new(message),
                }),
            };
            let _ = this.update(cx, |this, cx| {
                this.work = None;
                match result {
                    Ok(saved) => this.saved(rows, saved, cx),
                    Err(error) => this.not_saved(rows, error, cx),
                }
                cx.notify();
            });
        });
        self.work = Some(("Preparing to save…".into(), work));
        cx.notify();
    }

    /// How the session wrote the values of a query.
    async fn settings(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<Vec<String>, String> {
        let settling = this.read_with(cx, |this, _| this.settling.clone());
        if let Ok(Some(settling)) = settling {
            let _ = settling.recv().await;
        }
        let settings = this.read_with(cx, |this, _| this.settings.clone());
        settings.ok().flatten().ok_or_else(|| {
            "It isn't known how the session wrote these values. Run the query again, then make \
             your changes."
                .into()
        })
    }

    /// Shows the rows as the server has them now.
    fn saved(&mut self, rows: Vec<RowId>, saved: Vec<SavedRow>, cx: &mut Context<Self>) {
        let computed: Vec<_> = self
            .source
            .iter()
            .flat_map(|source| source.columns.iter().enumerate())
            .filter(|(_, name)| name.is_none())
            .map(|(column, _)| column)
            .collect();
        let count = rows.len();
        let hidden = self.change_model(cx, |model| {
            let (mut gone, mut added, mut hidden) = (Vec::new(), Vec::new(), 0);
            for (row, saved) in rows.into_iter().zip(saved) {
                match (row, saved) {
                    (RowId::Read(row), SavedRow::Now(mut cells)) => {
                        // What the query computed can't be read again.
                        for column in &computed {
                            cells[*column] = model.stored(row, *column);
                        }
                        model.replace(row, cells);
                    }
                    (RowId::Read(row), SavedRow::Deleted) => gone.push(row),
                    (RowId::Read(row), SavedRow::Hidden) => {
                        gone.push(row);
                        hidden += 1;
                    }
                    (RowId::New(_), SavedRow::Now(cells)) => added.push(cells),
                    (RowId::New(_), _) => hidden += 1,
                }
            }
            model.remove(&gone);
            if !added.is_empty() {
                model.add_saved(added);
            }
            hidden
        });
        self.discard(cx);
        let (rows, _) = self.size(cx);
        self.change_grid(cx, |grid| {
            if grid.selection.head().is_some_and(|(row, _)| row >= rows) {
                grid.selection.clear();
            }
        });
        let waits = self
            .source
            .as_ref()
            .is_some_and(|source| source.worker.is_in_transaction());
        let mut status = format!("Saved {}.", ui::count(count, "row", "rows"));
        if waits {
            status.push_str(" They are final once you commit the transaction.");
        }
        if hidden > 0 {
            let hidden = ui::count(hidden, "row", "rows");
            status.push_str(&format!(" {hidden} can't be read back and left the grid."));
        }
        self.set_status(status, false, cx);
        cx.emit(GridEvent::Changed);
    }

    fn not_saved(&mut self, rows: Vec<RowId>, error: SaveError, cx: &mut Context<Self>) {
        match error {
            SaveError::Failed { change, error } => {
                let row = change.and_then(|change| rows.get(change)).copied();
                self.problem = Some(format!("Nothing was saved. {}", error.message).into());
                self.mark_failed(row.into_iter().collect(), cx);
            }
            SaveError::Conflicts(conflicts) => {
                self.conflicts = conflicts
                    .into_iter()
                    .filter_map(|conflict| Some((*rows.get(conflict.change)?, conflict.kind)))
                    .collect();
                let rows = self.conflicts.iter().map(|(row, _)| *row).collect();
                self.mark_failed(rows, cx);
            }
        }
        self.set_status("Nothing was saved.", true, cx);
        cx.emit(GridEvent::Changed);
    }

    fn mark_failed(&mut self, rows: Vec<RowId>, cx: &mut Context<Self>) {
        let place = rows.first().and_then(|row| self.model(cx).place(*row));
        self.change_grid(cx, |grid| grid.failed = rows.into_iter().collect());
        if let Some(row) = place {
            let column = self
                .grid(cx)
                .selection
                .head()
                .map_or(0, |(_, column)| column);
            self.select_cell(row, column, cx);
        }
    }

    /// Shows what others did to the rows, next to what the user did.
    pub(super) fn show_conflicts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model(cx);
        let rows: Vec<_> = self
            .conflicts
            .iter()
            .map(|(row, kind)| describe(model, self.source.as_ref(), *row, kind))
            .collect();
        let rows = Rc::new(rows);
        let this = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, cx| {
            let choose = |id: &'static str, label: &'static str, keep: bool| {
                let this = this.clone();
                ui::button(id)
                    .label(label)
                    .flex_1()
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        let _ = this.update(cx, |this, cx| this.resolve(keep, cx));
                    })
            };
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let entries = rows.iter().map(|(title, note, lines)| {
                let cell = |text: SharedString| div().flex_1().min_w_0().truncate().child(text);
                let head = h_flex()
                    .gap_2()
                    .text_color(muted)
                    .child(cell("Column".into()))
                    .child(cell("Before".into()))
                    .child(cell("Now".into()))
                    .child(cell("Yours".into()));
                v_flex()
                    .gap_1()
                    .p_2()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title.clone()))
                    .children(note.clone().map(|note| div().child(note)))
                    .when(!lines.is_empty(), |entry| {
                        entry.child(head).children(lines.iter().map(|line| {
                            let cells = line.iter().cloned().map(cell);
                            h_flex().gap_2().children(cells.collect::<Vec<_>>())
                        }))
                    })
            });
            dialog
                .title("Somebody else changed these rows")
                .w(px(720.))
                .child(
                    v_flex()
                        .id("conflicts")
                        .gap_2()
                        .max_h(px(420.))
                        .overflow_y_scroll()
                        .text_sm()
                        .children(entries.collect::<Vec<_>>()),
                )
                .footer(
                    DialogFooter::new()
                        .child(DialogClose::new().trigger(|button| button.label("Cancel")))
                        .child(choose("take-theirs", "Drop my changes", false))
                        .child(choose("keep-mine", "Keep my changes", true).primary()),
                )
        });
    }

    /// Takes over what others did. The user's changes are put on top of that,
    /// ready to be saved again, or dropped.
    pub(super) fn resolve(&mut self, keep: bool, cx: &mut Context<Self>) {
        let conflicts = std::mem::take(&mut self.conflicts);
        let mut dropped = Vec::new();
        self.change_model(cx, |model| {
            let mut gone = Vec::new();
            for (row, kind) in conflicts {
                let RowId::Read(number) = row else {
                    continue;
                };
                match kind {
                    ConflictKind::Changed(now) => {
                        model.replace(number, now);
                        if !keep {
                            dropped.push(row);
                        }
                    }
                    ConflictKind::Gone => {
                        gone.push(number);
                        dropped.push(row);
                    }
                    ConflictKind::Several(_) => dropped.push(row),
                }
            }
            model.remove(&gone);
        });
        self.change_edits(cx, |edits| edits.forget(&dropped));
        let status = match self.has_changes(cx) {
            true => "The rows are up to date. Save again to write your changes.",
            false => "The rows are up to date.",
        };
        self.set_status(status, false, cx);
    }

    /// Does something once these values are there in full.
    pub(super) fn with_whole_values(
        &mut self,
        cells: Vec<(RowId, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let model = self.model(cx);
        let mut wanted: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        let mut count = 0;
        for (row, column) in cells {
            if let RowId::Read(number) = row
                && model.is_cut_originally(number, column)
            {
                wanted.entry(number).or_default().push(column);
                count += 1;
            }
        }
        if wanted.is_empty() {
            return then(self, window, cx);
        }
        if count > MAX_WHOLE_VALUES {
            return self.refuse(
                "This needs too many long values at once. Select fewer rows.",
                cx,
            );
        }
        if self.work.is_some() {
            return self.refuse("Wait until this is done.", cx);
        }
        let Some((source, finder)) = self
            .source
            .clone()
            .and_then(|source| source.finder.clone().map(|finder| (source, finder)))
        else {
            return self.refuse(
                "Only the start of long values was read, and these rows can't be found again.",
                cx,
            );
        };
        let queries: Vec<_> = wanted
            .into_iter()
            .map(|(row, columns)| {
                let names = columns.iter().map(|column| source.quoted(*column));
                let names: Vec<_> = names.collect();
                let sql = whole_values(&names.join(", "), row, &source, &finder, model);
                (row, columns, sql)
            })
            .collect();
        let work = cx.spawn_in(window, async move |this, cx| {
            let mut result = Ok(Vec::new());
            match source.worker.session().await {
                Ok(session) => {
                    for (row, columns, sql) in queries {
                        match session.fetch(&sql).await {
                            Ok(rows) if rows.len() == 1 => {
                                let first = rows.iter().next();
                                let values = first.map(|first| {
                                    let values = columns.iter().enumerate();
                                    values
                                        .map(|(ix, column)| (row, *column, first.stored(ix)))
                                        .collect::<Vec<_>>()
                                });
                                if let Ok(found) = &mut result {
                                    found.extend(values.into_iter().flatten());
                                }
                            }
                            Ok(_) => {
                                result = Err("The row was changed or deleted meanwhile. Load \
                                              the rows again."
                                    .to_owned());
                                break;
                            }
                            Err(error) => {
                                result = Err(error.message);
                                break;
                            }
                        }
                    }
                }
                Err(message) => result = Err(message),
            }
            let _ = this.update_in(cx, |this, window, cx| {
                this.work = None;
                cx.notify();
                match result {
                    Ok(values) => {
                        this.change_model(cx, |model| {
                            for (row, column, value) in values {
                                model.complete(row, column, value);
                            }
                        });
                        then(this, window, cx);
                    }
                    Err(message) => this.refuse(message, cx),
                }
            });
        });
        self.work = Some(("Loading long values…".into(), work));
        self.need_session("Loading long values…", cx);
    }

    /// Reads the rest of a picture without being asked, unless it is very
    /// large or something else goes on. What goes wrong is of no interest: the
    /// user can still ask for it.
    pub(super) fn load_picture(
        &mut self,
        row: u32,
        column: usize,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let is_same = |source: &Source| matches!(source.worker, Worker::Same(_));
        let source = self.source.clone().filter(|source| {
            // The rows that are still to come would be given up for it.
            self.work.is_none() && !(is_same(source) && self.grid(cx).is_waiting_for_more())
        });
        let Some((source, finder)) =
            source.and_then(|source| source.finder.clone().map(|finder| (source, finder)))
        else {
            return Task::ready(());
        };
        let name = source.quoted(column);
        let value = format!("case when octet_length({name}) <= {MAX_PICTURE} then {name} end");
        let sql = whole_values(&value, row, &source, &finder, self.model(cx));
        cx.spawn(async move |this, cx| {
            // Whoever goes through the rows doesn't stop at each.
            cx.background_executor().timer(PICTURE_AFTER).await;
            let Ok(session) = source.worker.session().await else {
                return;
            };
            let Ok(rows) = session.fetch(&sql).await else {
                return;
            };
            let value = rows.iter().next().and_then(|first| first.stored(0));
            let _ = this.update(cx, |this, cx| {
                let is_cut = |model: &Model| {
                    (row as usize) < model.loaded() && model.is_cut_originally(row, column)
                };
                if value.is_some() && is_cut(this.model(cx)) {
                    this.change_model(cx, |model| model.complete(row, column, value));
                }
            });
        })
    }
}

/// SQL that reads something from one row again.
fn whole_values(
    what: &str,
    row: u32,
    source: &Source,
    finder: &EditTarget,
    model: &Model,
) -> String {
    let locator = source.locator();
    let values = locator.iter();
    let values: Known = values
        .map(|(name, column)| (name.clone(), model.stored(row, *column)))
        .collect();
    let dialect = source.dialect;
    format!(
        "select {what} from {} where {}",
        dialect.qualified_name(&finder.name.schema, &finder.name.name),
        finder.locate(&values, dialect)
    )
}

type Described = (SharedString, Option<SharedString>, Vec<Vec<SharedString>>);

/// A conflict in words: a title, a remark, and a line for each column that
/// matters.
fn describe(model: &Model, source: Option<&Source>, row: RowId, kind: &ConflictKind) -> Described {
    let RowId::Read(number) = row else {
        return ("New row".into(), None, Vec::new());
    };
    let shown = |text: Option<&str>| SharedString::from(text.map_or("NULL".into(), preview));
    let locator = source.map(Source::locator).unwrap_or_default();
    let by_address = source.is_some_and(Source::is_by_address);
    let title = match by_address {
        true => format!("Row {}", ui::grouped(number as usize + 1)),
        false => {
            let key = locator
                .iter()
                .map(|(name, column)| format!("{name} {}", shown(model.original(number, *column))));
            key.collect::<Vec<_>>().join(", ")
        }
    };
    let (note, lines) = match kind {
        ConflictKind::Gone if by_address => (
            Some("This row was changed or deleted. What you did to it can't be saved."),
            Vec::new(),
        ),
        ConflictKind::Gone => (
            Some("This row was deleted. What you did to it can't be saved."),
            Vec::new(),
        ),
        ConflictKind::Several(_) => (
            Some("Several rows have this key, so nothing can be saved for it."),
            Vec::new(),
        ),
        ConflictKind::Changed(now) => {
            let is_deleted = model.edits.is_deleted(row);
            let lines = (0..model.columns.len()).filter_map(|column| {
                source?.columns.get(column)?.as_ref()?;
                let before = model.stored(number, column);
                let after = now.get(column)?;
                if before == *after {
                    return None;
                }
                // `5` and `'5'` look the same where any kind of value fits.
                let looks_same = before.as_deref() == after.as_deref();
                let shown_as = |value: Option<&Stored>| {
                    let text = shown(value.map(|value| value.text.as_str()));
                    match value.and_then(|value| value.storage).filter(|_| looks_same) {
                        Some(storage) => format!("{text} ({})", storage.name()).into(),
                        None => text,
                    }
                };
                let yours = match model.edits.value(row, column) {
                    _ if is_deleted => "Deleted".into(),
                    Some(NewValue::Default) => "DEFAULT".into(),
                    Some(value) => shown(value.text()),
                    None => "".into(),
                };
                let name = model.columns[column].info.name.clone().into();
                Some(vec![
                    name,
                    shown_as(before.as_ref()),
                    shown_as(after.as_ref()),
                    yours,
                ])
            });
            (
                is_deleted.then_some("You wanted to delete this row."),
                lines.collect(),
            )
        }
    };
    (title.into(), note.map(SharedString::from), lines)
}
