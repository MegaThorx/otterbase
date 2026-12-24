use gpui_kit::{
    component::resizable::{h_resizable, resizable_panel},
    component::table::{DataTable, TableEvent, TableState},
    component::{
        ActiveTheme as _, FocusableExt as _, Sizable as _, WindowExt as _, h_flex, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    ColumnInfo, Connection,
    catalog::ObjectName,
    data::{ConflictKind, Filter, Sort},
};
use serde::{Deserialize, Serialize};

use super::{
    ResultGrid, Source,
    edits::RowId,
    filter_bar::FilterBar,
    grouping::GroupView,
    model::{Model, Shown},
    panel::Panel,
    summary::Totals,
};
use crate::shell;

/// A grid with everything around it: a bar for changes and tools, a filter, a
/// panel for single values and rows, and a line about how it all is.
pub struct GridView {
    pub table: Entity<TableState<ResultGrid>>,
    /// The server filters and sorts, so somebody has to ask it. Otherwise only
    /// the loaded rows are looked at.
    pub(super) on_server: bool,
    pub(super) source: Option<Source>,
    /// Why there is no source.
    pub(super) fixed: Option<SharedString>,
    pub(super) filter: Filter,
    pub(super) filter_bar: Option<Entity<FilterBar>>,
    /// Filters and sorts loaded rows, one after another.
    pub(super) arranging: Task<()>,
    pub(super) panel: Entity<Panel>,
    pub(super) has_panel: bool,
    pub(super) groups: Option<Entity<GroupView>>,
    pub(super) is_group: bool,
    pub(super) status: SharedString,
    pub(super) is_failure: bool,
    /// The cell that was selected when something was refused, and what `status`
    /// said before. It says that again once another cell is selected.
    pub(super) refused: Option<(Option<(RowId, usize)>, SharedString)>,
    pub(super) totals: Option<Totals>,
    pub(super) summing: Task<()>,
    /// What is being done right now, such as saving. Dropping it stops it.
    pub(super) work: Option<(SharedString, Task<()>)>,
    is_loading: bool,
    /// For rows of a query: how the session wrote their values. Unknown as long
    /// as `settling` is open.
    pub(super) settings: Option<Vec<String>>,
    pub(super) settling: Option<async_channel::Receiver<()>>,
    /// The filter bar shows another filter than the one there is.
    is_bar_stale: bool,
    /// Something went wrong that the user has to know, above the rows.
    pub(super) problem: Option<SharedString>,
    pub(super) conflicts: Vec<(RowId, ConflictKind)>,
    /// Go to this row as soon as it is there.
    pub(super) target_row: Option<usize>,
    pub(super) autoscroll: Task<()>,
    seen: u64,
    _subscriptions: Vec<Subscription>,
}

pub enum GridEvent {
    /// Something that [`GridView::layout`] tells, or whether there are
    /// changes.
    Changed,
    /// The rows have to be read again, with this filter and order.
    Requery,
    /// Rows of another table that belong to one of these.
    Follow { table: ObjectName, filter: Filter },
    /// The rows behind the current group.
    DrillDown,
    /// The session the rows come from has to be free, for saving or reading.
    NeedsSession,
}

impl EventEmitter<GridEvent> for GridView {}

/// The grid the user worked in last, and the tab it is in.
#[derive(Default)]
struct Current(Option<(WeakEntity<GridView>, Option<EntityId>)>);

impl Global for Current {}

/// The grid that commands are for. None if it isn't on the screen.
pub fn current(cx: &App) -> Option<Entity<GridView>> {
    let (view, tab) = cx.try_global::<Current>()?.0.as_ref()?;
    (*tab == shell::active_tab(cx)).then(|| view.upgrade())?
}

/// Another grid takes the place of `gone`, or none does.
pub fn hand_over(gone: &[Entity<GridView>], to: Option<&Entity<GridView>>, cx: &mut App) {
    let Some(Current(Some((view, tab)))) = cx.try_global::<Current>() else {
        return;
    };
    if gone.iter().any(|gone| view == gone) {
        let next = to.map(|to| (to.downgrade(), *tab));
        cx.set_global(Current(next));
    }
}

/// How the columns are arranged, kept with a tab.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedLayout {
    /// Names from left to right, with their widths.
    columns: Vec<(String, f32)>,
    /// Names there were at all, so that new ones aren't taken for hidden.
    known: Vec<String>,
    frozen: usize,
}

impl GridView {
    pub fn new(
        message: &str,
        on_server: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = cx.weak_entity();
        let table = cx.new(|cx| {
            let mut grid = ResultGrid::new(view.clone());
            grid.show_message(message.to_owned());
            TableState::new(grid, window, cx)
                .sortable(false)
                .row_selectable(false)
                .col_selectable(false)
        });
        let panel = cx.new(|cx| Panel::new(view, window, cx));
        let handle = table.focus_handle(cx);
        let subscriptions = vec![
            cx.observe_in(&table, window, Self::table_changed),
            cx.subscribe(&table, |this, _, event, cx| match event {
                TableEvent::ColumnWidthsChanged(widths) => {
                    let widths = widths.clone();
                    this.change_model(cx, |model| {
                        for (shown, width) in model.shown.iter_mut().zip(widths.iter().skip(1)) {
                            shown.width = *width;
                        }
                    });
                    cx.emit(GridEvent::Changed);
                }
                TableEvent::MoveColumn(..) => cx.emit(GridEvent::Changed),
                _ => {}
            }),
            cx.on_focus_in(&handle, window, |this, _, cx| this.become_current(cx)),
        ];
        Self {
            table,
            on_server,
            source: None,
            fixed: None,
            filter: Filter::default(),
            filter_bar: None,
            arranging: Task::ready(()),
            panel,
            has_panel: false,
            groups: None,
            is_group: false,
            status: "Ready".into(),
            is_failure: false,
            refused: None,
            totals: None,
            summing: Task::ready(()),
            work: None,
            is_loading: false,
            settings: None,
            settling: None,
            is_bar_stale: false,
            problem: None,
            conflicts: Vec::new(),
            target_row: None,
            autoscroll: Task::ready(()),
            seen: 0,
            _subscriptions: subscriptions,
        }
    }

    pub fn become_current(&self, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        // The tab it is in may only become the active one now.
        cx.defer(move |cx| {
            let tab = shell::active_tab(cx);
            cx.set_global(Current(Some((view, tab))));
        });
    }

    pub(super) fn grid<'a>(&self, cx: &'a App) -> &'a ResultGrid {
        self.table.read(cx).delegate()
    }

    pub(super) fn model<'a>(&self, cx: &'a App) -> &'a Model {
        &self.grid(cx).model
    }

    /// The rows as they are now, for work on another thread.
    pub fn snapshot(&self, cx: &App) -> Model {
        self.model(cx).clone()
    }

    /// How many rows were read so far.
    pub fn loaded(&self, cx: &App) -> usize {
        self.model(cx).loaded()
    }

    /// Whether the server holds more rows back.
    pub fn has_more(&self, cx: &App) -> bool {
        self.grid(cx).is_waiting_for_more()
    }

    /// Changes the grid and draws it again.
    pub(super) fn change_grid<T>(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ResultGrid) -> T,
    ) -> T {
        self.table.update(cx, |table, cx| {
            let grid = table.delegate_mut();
            grid.version += 1;
            cx.notify();
            change(grid)
        })
    }

    pub(super) fn change_model<T>(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Model) -> T,
    ) -> T {
        self.change_grid(cx, |grid| change(&mut grid.model))
    }

    /// Like `change_model`, for columns that come, go, or move.
    pub(super) fn change_columns(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Model),
    ) {
        self.change_grid(cx, |grid| {
            change(&mut grid.model);
            grid.selection.clear();
        });
        self.table.update(cx, |table, cx| table.refresh(cx));
        cx.emit(GridEvent::Changed);
    }

    /// Runs after anything in the table was changed, by the mouse as well.
    fn table_changed(
        &mut self,
        _: Entity<TableState<ResultGrid>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let version = self.grid(cx).version;
        if self.seen != version {
            self.seen = version;
            if self.grid(cx).needs_fit && self.model(cx).rows() > 0 {
                self.fit_new_columns(window, cx);
            }
            let head = self.head_cell(cx);
            if let Some((_, before)) = self.refused.take_if(|(cell, _)| *cell != head) {
                self.set_status(before, false, cx);
            }
            self.sum_up(cx);
            if self.has_panel {
                self.show_in_panel(window, cx);
            }
            cx.notify();
        }
    }

    pub(super) fn show_in_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What was typed there belongs to the cell it showed until now.
        match self.panel.update(cx, |panel, cx| panel.take_value(cx)) {
            Ok(Some(value)) => self.set_values(vec![value], cx),
            Ok(None) => {}
            Err(problem) => self.refuse(format!("The value wasn't taken. {problem}"), cx),
        }
        let grid = self.grid(cx);
        let head = grid.selection.head();
        let at = head.and_then(|(row, place)| {
            let shown = grid.model.shown.get(place)?;
            Some((grid.model.row_id(row)?, shown.column))
        });
        let (model, source) = (grid.model.clone(), self.source.clone());
        let fixed = self.why_fixed(cx);
        self.panel.update(cx, |panel, cx| {
            panel.show(at, model, source, fixed, window, cx);
        });
    }

    pub fn toggle_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.has_panel = !self.has_panel;
        if self.has_panel {
            self.show_in_panel(window, cx);
            // The panel may cover the current cell once it is drawn.
            cx.on_next_frame(window, |this, _, cx| {
                if let Some((row, column)) = this.grid(cx).selection.head() {
                    this.reveal(row, column, cx);
                }
            });
        } else {
            // The cursor may have been in the panel.
            cx.focus_self(window);
        }
        cx.notify();
    }

    pub fn has_changes(&self, cx: &App) -> bool {
        !self.model(cx).edits.is_empty()
    }

    // What whoever loads the rows tells.

    /// Rows with these columns follow. The data can have more columns, which
    /// aren't shown; `cut_flags` is the place of the one that
    /// [`TableQuery`](otterbase_core::data::TableQuery) adds.
    pub fn start(
        &mut self,
        columns: &[ColumnInfo],
        cut_flags: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.source = None;
        self.fixed = None;
        self.problem = None;
        self.conflicts.clear();
        self.change_grid(cx, |grid| {
            // Loaded rows are looked at one by one, so their filter would
            // have to be started again.
            let sort = std::mem::take(&mut grid.sort);
            grid.start(columns, cut_flags);
            grid.sort = sort;
        });
        if !self.on_server {
            self.filter = Filter::default();
            self.filter_bar = None;
            self.change_grid(cx, |grid| grid.sort.clear());
        }
        self.table.update(cx, |table, cx| {
            table.refresh(cx);
            table.scroll_to_row(0, cx);
        });
        cx.notify();
    }

    /// All rows that were asked for are there.
    pub fn arrived(&mut self, cx: &mut Context<Self>) {
        if !self.on_server {
            self.arrange(cx);
        }
        self.follow_target(cx);
    }

    pub fn show_message(&mut self, message: &str, cx: &mut Context<Self>) {
        self.source = None;
        self.groups = None;
        self.target_row = None;
        let sort = self.grid(cx).sort.clone();
        let on_server = self.on_server;
        self.change_grid(cx, |grid| {
            grid.show_message(message.to_owned());
            if on_server {
                grid.sort = sort;
            }
        });
        self.table.update(cx, |table, cx| table.refresh(cx));
        cx.notify();
    }

    pub fn status(&self) -> SharedString {
        self.status.clone()
    }

    /// Other rows are on their way, so nothing must be done to these.
    pub fn set_loading(&mut self, is_loading: bool, cx: &mut Context<Self>) {
        if is_loading {
            self.work = Some(("Loading…".into(), Task::ready(())));
        } else if self.is_loading {
            self.work = None;
        }
        self.is_loading = is_loading;
        cx.notify();
    }

    /// The settings of the session are certain once this is closed.
    pub fn wait_for_settings(
        &mut self,
        settling: async_channel::Receiver<()>,
        likely: Option<Vec<String>>,
    ) {
        self.settings = likely;
        self.settling = Some(settling);
    }

    /// What the session says after the query. If it isn't what was likely
    /// before, nobody knows which of the two the values were written with.
    pub fn set_settings(&mut self, settings: Vec<String>) {
        let is_other = self.settings.as_ref().is_some_and(|old| *old != settings);
        self.settings = (!is_other).then_some(settings);
    }

    /// Changed rows can be saved again after the connection was lost.
    pub fn reconnected(&self, connection: &Connection) {
        if let Some(source) = &self.source {
            source.worker.reconnected(connection);
        }
    }

    /// Closed once it is known how the session wrote the values.
    pub fn settling(&self) -> Option<async_channel::Receiver<()>> {
        self.settling.clone()
    }

    /// Whether the session is needed for something, such as saving.
    pub fn is_working(&self) -> bool {
        self.work.is_some() && !self.is_loading
    }

    /// Whether other rows would throw something away.
    pub fn is_unsaved(&self, cx: &App) -> bool {
        self.has_changes(cx) || self.is_working()
    }

    pub fn set_status(
        &mut self,
        status: impl Into<SharedString>,
        is_failure: bool,
        cx: &mut Context<Self>,
    ) {
        self.status = status.into();
        self.is_failure = is_failure;
        self.refused = None;
        cx.notify();
    }

    /// Says which table the rows are from, or why nothing is known.
    pub fn set_source(
        &mut self,
        source: Result<Source, SharedString>,
        columns: Option<Vec<ColumnInfo>>,
        cx: &mut Context<Self>,
    ) {
        let notes = source.as_ref().map(Source::notes).unwrap_or_default();
        self.change_grid(cx, |grid| {
            grid.notes = notes;
            // Names of types that only the server knew.
            if let Some(columns) = columns
                && columns.len() == grid.model.columns.len()
            {
                let known = std::sync::Arc::make_mut(&mut grid.model.columns);
                for (known, info) in known.iter_mut().zip(columns) {
                    known.info = info;
                }
            }
        });
        match source {
            Ok(source) => {
                self.source = Some(source);
                self.fixed = None;
            }
            Err(why) => self.fixed = Some(why),
        }
        cx.notify();
    }

    /// Whether the table is known, or why there is none.
    pub fn is_resolved(&self) -> bool {
        self.source.is_some() || self.fixed.is_some()
    }

    pub fn filter(&self) -> &Filter {
        &self.filter
    }

    pub fn sort(&self, cx: &App) -> Vec<Sort> {
        let grid = self.grid(cx);
        let sort = grid.sort.iter().filter_map(|(column, descending)| {
            Some(Sort {
                column: grid.model.columns.get(*column)?.key.to_string(),
                descending: *descending,
            })
        });
        sort.collect()
    }

    /// The rows that were just asked for meet this filter and have this
    /// order. Only the server can tell which columns there are.
    pub fn expect_query(
        &mut self,
        filter: Filter,
        sort: Vec<(usize, bool)>,
        cx: &mut Context<Self>,
    ) {
        if self.filter != filter {
            self.filter = filter;
            self.is_bar_stale = self.filter_bar.is_some();
        }
        self.change_grid(cx, |grid| grid.sort = sort);
        cx.notify();
    }

    pub fn layout(&self, cx: &App) -> SavedLayout {
        let model = self.model(cx);
        let name = |column: usize| model.columns[column].key.to_string();
        SavedLayout {
            columns: model
                .shown
                .iter()
                .map(|shown| (name(shown.column), f32::from(shown.width)))
                .collect(),
            known: (0..model.columns.len()).map(name).collect(),
            frozen: model.frozen,
        }
    }

    /// Arranges the columns as they were, as far as they still exist.
    pub fn set_layout(&mut self, layout: &SavedLayout, cx: &mut Context<Self>) {
        if layout.columns.is_empty() {
            return;
        }
        self.change_grid(cx, |grid| grid.needs_fit = false);
        self.change_columns(cx, |model| {
            let mut shown: Vec<_> = layout
                .columns
                .iter()
                .filter_map(|(name, width)| {
                    let column = model.column_by_key(name)?;
                    let width = px(width.clamp(40., 1200.));
                    Some(Shown { column, width })
                })
                .collect();
            let is_new = |shown: &&Shown| {
                let key = model.columns[shown.column].key.as_ref();
                !layout.known.iter().any(|known| known == key)
            };
            shown.extend(model.shown.iter().filter(is_new).copied());
            if !shown.is_empty() {
                model.frozen = layout.frozen.min(shown.len());
                model.shown = shown;
            }
        });
    }

    /// Does something that would lose changes only if the user agrees.
    pub fn when_saved(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.work.is_some() && !self.is_loading {
            return self.refuse("Wait until this is done.", cx);
        }
        if !self.has_changes(cx) {
            return then(self, window, cx);
        }
        let this = cx.weak_entity();
        let then = std::rc::Rc::new(then);
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, then, kept) = (this.clone(), then.clone(), this.clone());
            dialog
                .title("Discard your changes?")
                .description("The rows would be read again. Changes that aren't saved are lost.")
                .button_props(
                    gpui_kit::component::dialog::DialogButtonProps::default()
                        .ok_text("Discard")
                        .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                        .cancel_text("Keep editing")
                        .show_cancel(true),
                )
                .on_cancel(move |_, _, cx| {
                    // The bar may already show a filter that isn't used now.
                    let _ = kept.update(cx, |this, cx| {
                        this.is_bar_stale = this.filter_bar.is_some();
                        cx.notify();
                    });
                    true
                })
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.discard(cx);
                        then(this, window, cx);
                    });
                    true
                })
        });
    }
}

impl GridView {
    /// Takes over what is still being typed in a cell or in the panel, then
    /// goes on, unless that can't be meant.
    pub fn settle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let editor = self.grid(cx).editor.clone();
        let has_input = editor.is_some() || self.has_panel;
        if let Some(editor) = editor {
            editor.update(cx, |editor, cx| editor.accept(window, cx));
        }
        if self.has_panel {
            self.panel.update(cx, |panel, cx| panel.settle(window, cx));
        }
        if !has_input {
            return then(self, window, cx);
        }
        let this = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = this.update(cx, |this, cx| {
                let has_problem = this.has_panel && this.panel.read(cx).has_problem();
                if !this.is_editing(cx) && !has_problem {
                    then(this, window, cx);
                }
            });
        });
    }

    pub fn is_editable(&self, cx: &App) -> bool {
        self.why_fixed(cx).is_none()
    }

    /// Whether there is something to save, or could be: a cell or the panel
    /// may be in the middle of being edited.
    pub fn may_save(&self, cx: &App) -> bool {
        self.has_changes(cx) || (self.is_editable(cx) && (self.is_editing(cx) || self.has_panel))
    }

    /// Loads everything the server still holds back.
    pub fn load_all(&mut self, cx: &mut Context<Self>) {
        self.target_row = Some(usize::MAX);
        self.follow_target(cx);
    }

    /// Goes where the foreign key of the current column leads.
    pub fn follow_reference(&mut self, cx: &mut Context<Self>) {
        let grid = self.grid(cx);
        let found = super::menus::references(self, grid, cx);
        let column = grid.selection.head().and_then(|(_, place)| {
            let column = grid.model.shown.get(place)?.column;
            self.source.as_ref()?.columns.get(column)?.clone()
        });
        let details = self.source.as_ref().map(|source| source.relations(cx));
        let keys = details
            .iter()
            .flat_map(|details| &details.relation.foreign_keys);
        let key = keys.into_iter().find(|key| {
            column
                .as_ref()
                .is_some_and(|name| key.columns.contains(name))
        });
        let place = match key {
            Some(key) => found.iter().position(|(_, table, filter)| {
                let mut conditions = filter.conditions.iter();
                *table == key.references
                    && conditions
                        .all(|condition| key.referenced_columns.contains(&condition.column))
            }),
            None if found.len() == 1 => Some(0),
            None => None,
        };
        match place.and_then(|place| found.into_iter().nth(place)) {
            Some((_, table, filter)) => cx.emit(GridEvent::Follow { table, filter }),
            None => self.refuse(
                "This value refers to nothing. Right-click the row to see what belongs to it.",
                cx,
            ),
        }
    }
}

impl Focusable for GridView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.table.focus_handle(cx)
    }
}

impl Render for GridView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(groups) = &self.groups {
            return div().size_full().child(groups.clone()).into_any_element();
        }
        // It may have had the focus before it was first drawn. Next to another
        // group of tabs, only the focus tells whether it is in the active tab:
        // commands must never reach the rows of the other one.
        let is_here =
            !shell::is_split(cx) || self.table.focus_handle(cx).contains_focused(window, cx);
        if is_here && current(cx).is_none() {
            self.become_current(cx);
        }
        if self.is_bar_stale && !self.is_loading {
            self.is_bar_stale = false;
            self.filter_bar = None;
            self.show_filter(window, cx);
        }
        let has_rows = !self.model(cx).columns.is_empty() && self.grid(cx).message().is_empty();
        let message = self.grid(cx).message().clone();
        // A selected cell already shows where the keyboard is.
        let has_ring = self.grid(cx).selection.head().is_none();
        let table = match message.is_empty() {
            true => div().id("grid-rows").size_full().child(
                DataTable::new(&self.table)
                    .bordered(false)
                    .focus_ring(has_ring)
                    .small(),
            ),
            false => div()
                .id("grid-message")
                .track_focus(&self.table.focus_handle(cx))
                .size_full()
                .overflow_y_scroll()
                .p_4()
                .text_color(cx.theme().muted_foreground)
                .child(message),
        };
        let rows = match self.has_panel && has_rows {
            true => h_resizable("grid-panels")
                .child(resizable_panel().child(table))
                .child(
                    resizable_panel()
                        .size(px(340.))
                        .size_range(px(220.)..px(1200.))
                        .child(self.panel.clone()),
                )
                .into_any_element(),
            false => table.into_any_element(),
        };
        self.on_keys(v_flex(), cx)
            .size_full()
            .children(has_rows.then(|| self.toolbar(cx)))
            .children(
                self.filter_bar
                    .clone()
                    .filter(|_| has_rows || self.on_server),
            )
            .children(self.banner(cx))
            .child(div().flex_1().min_h_0().child(rows))
            .child(self.status_line(window, cx))
            .into_any_element()
    }
}

impl GridView {
    fn status_line(&self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let status = match &self.work {
            Some((work, _)) => work.clone(),
            None => self.status.clone(),
        };
        h_flex()
            .id("result-status")
            .flex_shrink_0()
            .h(px(28.))
            .px_3()
            .gap_4()
            .border_t_1()
            .border_color(theme.border)
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(self.is_failure && self.work.is_none(), |line| {
                        line.text_color(theme.danger)
                    })
                    .child(status),
            )
            .children(
                self.arranged_text(cx)
                    .map(|text| div().flex_shrink_0().child(text)),
            )
            .children(self.totals_line(cx))
    }

    fn banner(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        use gpui_kit::component::button::{Button, ButtonVariants as _};
        let theme = cx.theme();
        let has_conflicts = !self.conflicts.is_empty();
        let text = match has_conflicts {
            true => {
                let rows = super::super::count(self.conflicts.len(), "row was", "rows were");
                format!("Nothing was saved. {rows} changed by somebody else meanwhile.").into()
            }
            false => self.problem.clone()?,
        };
        Some(
            h_flex()
                .id("grid-problem")
                .flex_shrink_0()
                .px_3()
                .py_1()
                .gap_2()
                .text_sm()
                .bg(theme.danger.opacity(0.12))
                .border_b_1()
                .border_color(theme.danger.opacity(0.4))
                .child(div().flex_1().min_w_0().child(text))
                .when(has_conflicts, |banner| {
                    banner.child(Button::new("resolve").label("Compare…").xsmall().on_click(
                        cx.listener(|this, _, window, cx| {
                            this.show_conflicts(window, cx);
                        }),
                    ))
                })
                .child(
                    Button::new("dismiss-problem")
                        .label("Dismiss")
                        .xsmall()
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.problem = None;
                            this.conflicts.clear();
                            this.change_grid(cx, |grid| grid.failed.clear());
                            cx.notify();
                        })),
                ),
        )
    }
}
