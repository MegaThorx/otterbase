//! The rows that differ, with their values from both sides. They are in a
//! file, of which only what can be seen is read.

use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
    sync::Arc,
};

use gpui_kit::{
    component::{
        ActiveTheme as _,
        checkbox::Checkbox,
        h_flex,
        table::{Column, TableDelegate, TableState},
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Stored,
    compare::{Paired, RowDiff, RowState, Spool, State},
};

use crate::ui::diff::{state_color, state_sign};

const PAGE: usize = 200;
/// How many pages are kept.
const KEPT: usize = 12;
/// Characters of a value that a cell shows.
const SHOWN: usize = 200;

pub type Rows = Entity<TableState<DiffRows>>;

/// Other rows are ticked now.
pub struct Ticked;

impl EventEmitter<Ticked> for TableState<DiffRows> {}

/// How a row stands in the words that schemas are compared with.
pub fn as_state(state: RowState) -> State {
    match state {
        RowState::Missing => State::Missing,
        RowState::Different => State::Different,
        RowState::Extra => State::Extra,
    }
}

type Page = Vec<(u64, RowDiff)>;

pub struct DiffRows {
    pair: Option<Arc<Paired>>,
    spool: Option<Arc<Spool>>,
    /// Only these are shown.
    pub state: Option<RowState>,
    /// Rows that stay as they are, by their number among all.
    pub except: BTreeMap<u64, RowState>,
    /// By the number of the page. An empty one is being read.
    pages: HashMap<usize, Option<Page>>,
    reading: HashMap<usize, Task<()>>,
}

impl DiffRows {
    pub fn new() -> Self {
        Self {
            pair: None,
            spool: None,
            state: None,
            except: BTreeMap::new(),
            pages: HashMap::new(),
            reading: HashMap::new(),
        }
    }

    pub fn set(
        &mut self,
        found: Option<(Arc<Paired>, Arc<Spool>)>,
        except: BTreeMap<u64, RowState>,
    ) {
        let (pair, spool) = found.unzip();
        (self.pair, self.spool, self.except) = (pair, spool, except);
        self.forget();
    }

    pub fn show(&mut self, state: Option<RowState>) {
        self.state = state;
        self.forget();
    }

    fn forget(&mut self) {
        self.pages.clear();
        self.reading.clear();
    }

    pub fn row(&self, ix: usize) -> Option<&(u64, RowDiff)> {
        self.pages.get(&(ix / PAGE))?.as_ref()?.get(ix % PAGE)
    }

    pub fn pair(&self) -> Option<&Arc<Paired>> {
        self.pair.as_ref()
    }

    fn want(&mut self, rows: Range<usize>, cx: &mut Context<TableState<Self>>) {
        let Some(spool) = self.spool.clone() else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        let wanted = rows.start / PAGE..=(rows.end - 1) / PAGE;
        if self.pages.len() > KEPT {
            self.pages.retain(|page, _| wanted.contains(page));
            self.reading.retain(|page, _| wanted.contains(page));
        }
        for page in wanted {
            if self.pages.contains_key(&page) {
                continue;
            }
            self.pages.insert(page, None);
            let (spool, state) = (spool.clone(), self.state);
            let read =
                cx.background_spawn(async move { spool.read(state, (page * PAGE) as u64, PAGE) });
            let task = cx.spawn(async move |table, cx| {
                let read = read.await;
                let _ = table.update(cx, |table, cx| {
                    let rows = table.delegate_mut();
                    rows.reading.remove(&page);
                    // One that can't be read is tried again when it is wanted.
                    match read {
                        Ok(found) => drop(rows.pages.insert(page, Some(found))),
                        Err(_) => drop(rows.pages.remove(&page)),
                    }
                    cx.notify();
                });
            });
            self.reading.insert(page, task);
        }
    }

    pub fn tick(&mut self, ix: usize) {
        let Some((id, state)) = self.row(ix).map(|(id, row)| (*id, row.state)) else {
            return;
        };
        if self.except.remove(&id).is_none() {
            self.except.insert(id, state);
        }
    }
}

/// The start of a value on one line.
fn short(value: Option<&Stored>) -> SharedString {
    let Some(value) = value else {
        return "NULL".into();
    };
    let mut text: String = value.chars().take(SHOWN).collect();
    if value.len() > text.len() {
        text.push('…');
    }
    if text.contains(['\n', '\t', '\r']) {
        text = text.replace(['\n', '\t', '\r'], " ");
    }
    text.into()
}

/// The same with what it is, where that is all the difference.
fn with_kind(value: Option<&Stored>, kind: Option<&str>) -> SharedString {
    match kind {
        Some(kind) => format!("{} ({kind})", short(value)).into(),
        None => short(value),
    }
}

impl TableDelegate for DiffRows {
    fn columns_count(&self, _: &App) -> usize {
        self.pair.as_ref().map_or(0, |pair| pair.columns.len() + 1)
    }

    fn rows_count(&self, _: &App) -> usize {
        let count = self.spool.as_ref().map(|spool| spool.count(self.state));
        count.unwrap_or(0) as usize
    }

    fn column(&self, ix: usize, _: &App) -> Column {
        let column = ix.checked_sub(1).and_then(|ix| {
            let columns = &self.pair.as_ref()?.columns;
            columns.get(ix)
        });
        let Some(column) = column else {
            return Column::new("change", "").width(px(52.)).resizable(false);
        };
        let width = match column.is_key {
            true => 120.,
            false => 180.,
        };
        Column::new(column.now.clone(), column.now.clone())
            .width(px(width))
            .min_width(px(40.))
    }

    fn visible_rows_changed(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        self.want(range, cx);
    }

    fn row_key(&self, row: usize, _: &App) -> Option<gpui_kit::component::SelectionKey> {
        Some((row as u64).into())
    }

    fn render_td(
        &mut self,
        ix: usize,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        // The table asks for rows only when it scrolls.
        self.want(ix..ix + 1, cx);
        let theme = cx.theme();
        let Some((id, row)) = self.row(ix) else {
            return div().into_any_element();
        };
        let state = as_state(row.state);
        let is_off = self.except.contains_key(id);
        let Some(column) = column.checked_sub(1) else {
            return h_flex()
                .size_full()
                .gap_2()
                .child(
                    Checkbox::new(("row", ix))
                        .tab_stop(false)
                        .accessibility_label("Change this row")
                        .checked(!is_off)
                        .on_click(cx.listener(move |table, _, _, cx| {
                            table.delegate_mut().tick(ix);
                            cx.emit(Ticked);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .text_color(state_color(state, cx))
                        .child(state_sign(state)),
                )
                .into_any_element();
        };
        let (now, wanted) = (row.now.get(column), row.wanted.get(column));
        let muted = theme.muted_foreground;
        let kinds = row.kinds(column).unwrap_or_default();
        let part = |value: Option<&Option<Stored>>, kind: Option<&str>, color: Hsla| {
            let value = value.and_then(Option::as_ref);
            let text = with_kind(value, kind);
            div()
                .min_w_0()
                // Only what is long has to give way.
                .when(text.chars().count() <= 6, |part| part.flex_shrink_0())
                .truncate()
                .px_1()
                .rounded(px(3.))
                .bg(color.opacity(0.18))
                .when(value.is_none(), |part| part.italic().text_color(muted))
                .child(text)
        };
        let cell = h_flex()
            .size_full()
            .gap_1()
            .when(is_off, |c| c.opacity(0.5));
        if row.changed.get(column) == Some(&true) {
            return cell
                .child(part(now, kinds[0], theme.danger))
                .child(div().flex_shrink_0().text_color(muted).child("→"))
                .child(part(wanted, kinds[1], theme.success))
                .into_any_element();
        }
        let value = now.or(wanted).and_then(Option::as_ref);
        cell.child(
            div()
                .min_w_0()
                .truncate()
                .when(value.is_none(), |text| text.italic().text_color(muted))
                .when(state == State::Different, |text| text.text_color(muted))
                .child(short(value)),
        )
        .into_any_element()
    }

    fn cell_text(&self, row: usize, column: usize, _: &App) -> String {
        let (Some((_, row)), Some(column)) = (self.row(row), column.checked_sub(1)) else {
            return String::new();
        };
        let kinds = row.kinds(column).unwrap_or_default();
        let text =
            |value: Option<&Option<Stored>>, kind| with_kind(value.and_then(Option::as_ref), kind);
        let (now, wanted) = (row.now.get(column), row.wanted.get(column));
        match row.changed.get(column) {
            Some(true) => format!("{} → {}", text(now, kinds[0]), text(wanted, kinds[1])),
            _ => text(now.or(wanted), None).to_string(),
        }
    }

    fn cell_label(&self, row: usize, column: usize, cx: &App) -> Option<SharedString> {
        Some(self.cell_text(row, column, cx).into())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let text = match self.spool.as_ref().map(|spool| spool.count(None)) {
            Some(0) => "All rows are the same.",
            Some(_) => "There are no such rows.",
            None => "",
        };
        div()
            .size_full()
            .p_4()
            .text_center()
            .text_color(cx.theme().muted_foreground)
            .child(text)
    }
}
