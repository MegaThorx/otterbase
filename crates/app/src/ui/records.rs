//! A table for lists of things, such as sessions or indexes. Rows of a query
//! belong into the grid instead.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, h_flex,
        menu::PopupMenu,
        table::{Column, ColumnSort, DataTable, TableDelegate, TableState},
    },
    prelude::*,
    *,
};

/// Something a table has a row for.
pub trait Record: 'static {
    /// The same for the same thing after reading it again, so that it stays
    /// selected.
    fn key(&self) -> u64;

    fn columns() -> Vec<RecordColumn<Self>>
    where
        Self: Sized;
}

/// Makes a [`Record::key`] from what identifies something.
pub fn record_key(parts: impl std::hash::Hash) -> u64 {
    use std::hash::{DefaultHasher, Hasher as _};
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

enum Order<T> {
    Text,
    /// Numbers, which are most interesting from the top.
    Number(fn(&T) -> Option<f64>),
}

pub struct RecordColumn<T> {
    is_hidden: bool,
    title: &'static str,
    width: f32,
    is_code: bool,
    text: fn(&T) -> String,
    order: Order<T>,
    color: Option<fn(&T, &App) -> Option<Hsla>>,
    draw: Option<fn(&T, &App) -> AnyElement>,
}

impl<T> RecordColumn<T> {
    pub fn new(title: &'static str, width: f32, text: fn(&T) -> String) -> Self {
        Self {
            is_hidden: false,
            title,
            width,
            is_code: false,
            text,
            order: Order::Text,
            color: None,
            draw: None,
        }
    }

    pub fn code(mut self) -> Self {
        self.is_code = true;
        self
    }

    /// Sorts by a number, and is on the right.
    pub fn number(mut self, number: fn(&T) -> Option<f64>) -> Self {
        self.order = Order::Number(number);
        self
    }

    pub fn color(mut self, color: fn(&T, &App) -> Option<Hsla>) -> Self {
        self.color = Some(color);
        self
    }

    /// Shows something else than plain text.
    pub fn draw(mut self, draw: fn(&T, &App) -> AnyElement) -> Self {
        self.draw = Some(draw);
        self
    }
}

type Menu<T> = Rc<dyn Fn(&T, PopupMenu, &mut Window, &mut App) -> PopupMenu>;
type Filter<T> = Box<dyn Fn(&T) -> bool>;

pub struct Records<T: Record> {
    columns: Vec<RecordColumn<T>>,
    rows: Vec<T>,
    /// The rows that fit the filters, in the order they are shown.
    shown: Vec<usize>,
    text: String,
    filter: Option<Filter<T>>,
    sort: Option<(usize, bool)>,
    menu: Option<Menu<T>>,
    /// Shown instead of rows.
    message: SharedString,
}

pub type RecordTable<T> = Entity<TableState<Records<T>>>;

/// Makes a table without rows. `menu` fills the context menu of a row.
pub fn record_table<T: Record>(
    menu: impl Fn(&T, PopupMenu, &mut Window, &mut App) -> PopupMenu + 'static,
    window: &mut Window,
    cx: &mut App,
) -> RecordTable<T> {
    let records = Records {
        columns: T::columns(),
        rows: Vec::new(),
        shown: Vec::new(),
        text: String::new(),
        filter: None,
        sort: None,
        menu: Some(Rc::new(menu)),
        message: "Nothing here.".into(),
    };
    cx.new(|cx| {
        TableState::new(records, window, cx)
            .col_movable(false)
            .col_selectable(false)
    })
}

/// How such a table looks everywhere.
pub fn record_view<T: Record>(table: &RecordTable<T>, label: &'static str) -> impl IntoElement {
    DataTable::new(table)
        .small()
        .bordered(false)
        .accessibility_label(label)
}

/// What features do with a table of records.
pub trait RecordTableExt<T: Record> {
    fn set_rows(&self, rows: Vec<T>, cx: &mut App);
    fn set_text(&self, text: &str, cx: &mut App);
    fn set_filter(&self, filter: impl Fn(&T) -> bool + 'static, cx: &mut App);
    fn set_message(&self, message: impl Into<SharedString>, cx: &mut App);
    /// Sorts by a column until the user picks another.
    fn sort_by(&self, title: &str, cx: &mut App);
    /// Leaves out columns that a server has nothing for.
    fn hide(&self, titles: &[&str], cx: &mut App);
    fn selected<'a>(&self, cx: &'a App) -> Option<&'a T>;
    fn count(&self, cx: &App) -> usize;
}

impl<T: Record> RecordTableExt<T> for RecordTable<T> {
    fn set_rows(&self, rows: Vec<T>, cx: &mut App) {
        change(self, cx, |records| records.rows = rows);
    }

    fn set_text(&self, text: &str, cx: &mut App) {
        let text = text.trim().to_lowercase();
        change(self, cx, |records| records.text = text);
    }

    fn set_filter(&self, filter: impl Fn(&T) -> bool + 'static, cx: &mut App) {
        change(self, cx, |records| records.filter = Some(Box::new(filter)));
    }

    fn set_message(&self, message: impl Into<SharedString>, cx: &mut App) {
        let message = message.into();
        change(self, cx, |records| records.message = message);
    }

    fn sort_by(&self, title: &str, cx: &mut App) {
        change(self, cx, |records| {
            let mut columns = records.columns.iter();
            let Some(column) = columns.position(|column| column.title == title) else {
                return;
            };
            let is_down = matches!(records.columns[column].order, Order::Number(_));
            records.sort = Some((column, is_down));
        });
    }

    fn hide(&self, titles: &[&str], cx: &mut App) {
        let is_same = |column: &RecordColumn<T>| column.is_hidden == titles.contains(&column.title);
        if self.read(cx).delegate().columns.iter().all(is_same) {
            return;
        }
        change(self, cx, |records| {
            for column in &mut records.columns {
                column.is_hidden = titles.contains(&column.title);
            }
        });
    }

    fn selected<'a>(&self, cx: &'a App) -> Option<&'a T> {
        let table = self.read(cx);
        table.delegate().row(table.selected_row()?)
    }

    fn count(&self, cx: &App) -> usize {
        self.read(cx).delegate().shown.len()
    }
}

fn change<T: Record>(table: &RecordTable<T>, cx: &mut App, change: impl FnOnce(&mut Records<T>)) {
    table.update(cx, |table, cx| {
        // A refresh asks the columns for their widths again, which must not
        // undo what the user dragged.
        let places = table.delegate().shown_columns();
        let widths: Vec<_> = (0..places.len()).map(|ix| table.col_width(ix)).collect();
        let records = table.delegate_mut();
        for (place, width) in places.into_iter().zip(widths) {
            if let Some(width) = width {
                records.columns[place].width = width.into();
            }
        }
        change(records);
        records.arrange();
        table.refresh(cx);
        cx.notify();
    });
}

impl<T: Record> Records<T> {
    pub fn row(&self, row: usize) -> Option<&T> {
        self.rows.get(*self.shown.get(row)?)
    }

    fn shown_columns(&self) -> Vec<usize> {
        let columns = self.columns.iter().enumerate();
        columns
            .filter(|(_, column)| !column.is_hidden)
            .map(|(ix, _)| ix)
            .collect()
    }

    /// Where the column at this place of the table is in the list of all.
    fn place(&self, shown: usize) -> usize {
        let mut columns = self.columns.iter().enumerate();
        let column = columns
            .by_ref()
            .filter(|(_, column)| !column.is_hidden)
            .nth(shown);
        column.map_or(0, |(ix, _)| ix)
    }

    fn arrange(&mut self) {
        let fits = |row: &T| {
            let by_text = self.text.is_empty()
                || self
                    .columns
                    .iter()
                    .filter(|it| !it.is_hidden)
                    .any(|column| {
                        let text = (column.text)(row);
                        text.to_lowercase().contains(&self.text)
                    });
            by_text && self.filter.as_ref().is_none_or(|filter| filter(row))
        };
        let rows = self.rows.iter().enumerate();
        let mut shown: Vec<_> = rows
            .filter(|(_, row)| fits(row))
            .map(|(ix, _)| ix)
            .collect();
        if let Some((column, is_down)) = self.sort {
            let column = &self.columns[column];
            shown.sort_by(|a, b| {
                let (a, b) = (&self.rows[*a], &self.rows[*b]);
                let order = match column.order {
                    // Those that aren't known are the smallest.
                    Order::Number(number) => {
                        let number = |row| number(row).unwrap_or(f64::NEG_INFINITY);
                        number(a).total_cmp(&number(b))
                    }
                    _ => (column.text)(a)
                        .to_lowercase()
                        .cmp(&(column.text)(b).to_lowercase()),
                };
                if is_down { order.reverse() } else { order }
            });
        }
        self.shown = shown;
    }
}

impl<T: Record> TableDelegate for Records<T> {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.iter().filter(|it| !it.is_hidden).count()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.shown.len()
    }

    fn column(&self, ix: usize, _: &App) -> Column {
        let ix = self.place(ix);
        let column = &self.columns[ix];
        let result = Column::new(column.title, column.title)
            .width(px(column.width))
            .min_width(px(40.));
        let is_right = matches!(column.order, Order::Number(_));
        let result = match is_right {
            true => result.text_right(),
            false => result,
        };
        match self.sort {
            Some((sorted, is_down)) if sorted == ix => match is_down {
                true => result.descending(),
                false => result.ascending(),
            },
            // The boxes to tick.
            _ if column.title.is_empty() => result,
            _ => result.sortable(),
        }
    }

    fn perform_sort(
        &mut self,
        ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let ix = self.place(ix);
        self.sort = match sort {
            ColumnSort::Default => None,
            ColumnSort::Ascending => Some((ix, false)),
            ColumnSort::Descending => Some((ix, true)),
        };
        self.arrange();
        cx.notify();
    }

    fn row_key(&self, row: usize, _: &App) -> Option<gpui_kit::component::SelectionKey> {
        Some(self.row(row)?.key().into())
    }

    fn render_td(
        &mut self,
        row: usize,
        ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let column = &self.columns[self.place(ix)];
        let Some(record) = self.row(row) else {
            return div().into_any_element();
        };
        if let Some(draw) = column.draw {
            return draw(record, cx);
        }
        let color = column.color.and_then(|color| color(record, cx));
        // Only the first line fits, and long ones take time to lay out.
        let mut text: String = (column.text)(record).chars().take(400).collect();
        if text.contains(['\n', '\t']) {
            text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        h_flex()
            .size_full()
            .when(matches!(column.order, Order::Number(_)), |this| {
                this.justify_end()
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(column.is_code, |this| {
                        this.font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                    })
                    .when_some(color, |this, color| this.text_color(color))
                    .child(text),
            )
            .into_any_element()
    }

    fn cell_label(&self, row: usize, ix: usize, cx: &App) -> Option<SharedString> {
        Some(self.cell_text(row, ix, cx).into())
    }

    fn cell_text(&self, row: usize, ix: usize, _: &App) -> String {
        let record = self.row(row);
        record.map_or_else(String::new, |record| {
            (self.columns[self.place(ix)].text)(record)
        })
    }

    fn context_menu(
        &mut self,
        row: usize,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        match (self.row(row), self.menu.clone()) {
            (Some(record), Some(fill)) => fill(record, menu, window, cx),
            _ => menu,
        }
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let message = match self.rows.is_empty() {
            true => self.message.clone(),
            false => "Nothing fits the filter.".into(),
        };
        div()
            .size_full()
            .p_4()
            .text_center()
            .text_color(cx.theme().muted_foreground)
            .child(message)
    }
}
