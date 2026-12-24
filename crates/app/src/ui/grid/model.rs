use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use gpui_kit::{Pixels, SharedString, px};
use otterbase_core::{
    ColumnInfo, RowBatch, Storage, Stored, TypeCategory,
    data::{Filter, NewValue, OutputColumn, SortKey},
};

use super::edits::{Edits, RowId};

/// A row whose values are known in full, in place of the one that was read.
type Row = Arc<[Option<Stored>]>;

/// Rows as they arrived, in their compact form. Never changes once it is
/// there, so copies are cheap and can go to other threads.
#[derive(Clone, Default)]
struct Data {
    batches: Vec<Arc<RowBatch>>,
    /// Index of the first row of each batch.
    starts: Vec<usize>,
    rows: usize,
}

impl Data {
    fn push(&mut self, batch: RowBatch) {
        self.starts.push(self.rows);
        self.rows += batch.rows();
        self.batches.push(Arc::new(batch));
    }

    fn cell(&self, row: usize, column: usize) -> Option<&str> {
        let batch = self.starts.partition_point(|start| *start <= row) - 1;
        self.batches[batch].cell(row - self.starts[batch], column)
    }

    fn storage(&self, row: usize, column: usize) -> Option<Storage> {
        let batch = self.starts.partition_point(|start| *start <= row) - 1;
        self.batches[batch].storage(row - self.starts[batch], column)
    }

    fn stored(&self, row: usize, column: usize) -> Option<Stored> {
        let batch = self.starts.partition_point(|start| *start <= row) - 1;
        let (batch, row) = (&self.batches[batch], row - self.starts[batch]);
        Some(Stored::new(
            batch.cell(row, column)?,
            batch.storage(row, column),
        ))
    }
}

/// A column of the result.
#[derive(Clone, Debug)]
pub struct GridColumn {
    pub info: ColumnInfo,
    /// Its name, or `id (2)` if there is another `id` before it. Sorting and
    /// filtering refer to it.
    pub key: SharedString,
}

/// A column on the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shown {
    /// Which column of the result.
    pub column: usize,
    pub width: Pixels,
}

/// What a cell shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cell<'a> {
    Text(&'a str),
    Null,
    /// The table will fill it in.
    Default,
}

impl<'a> Cell<'a> {
    pub fn text(self) -> Option<&'a str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Null | Self::Default => None,
        }
    }

    fn of(value: &'a NewValue) -> Self {
        match value {
            NewValue::Text(text) => Self::Text(text),
            NewValue::Stored(value) => Self::Text(&value.text),
            NewValue::Null => Self::Null,
            NewValue::Default => Self::Default,
        }
    }
}

/// The rows of a grid with everything that was done to them. A clone is a
/// cheap snapshot for work on another thread.
#[derive(Clone, Default)]
pub struct Model {
    pub columns: Arc<Vec<GridColumn>>,
    /// Columns on the screen from left to right. The first `frozen` stay in
    /// place.
    pub shown: Vec<Shown>,
    pub frozen: usize,
    data: Data,
    /// Rows that were saved or read in full since.
    replaced: Arc<HashMap<u32, Row>>,
    /// The rows there are, in the order they came, unless some were added or
    /// removed since.
    all: Option<Arc<Vec<u32>>>,
    /// The rows to show, if they are filtered or sorted here.
    order: Option<Arc<Vec<u32>>>,
    /// Which column of the data says what was cut; see `TableQuery`.
    pub cut_flags: Option<usize>,
    pub edits: Arc<Edits>,
}

pub fn default_width(info: &ColumnInfo) -> Pixels {
    px((info.name.chars().count() as f32 * 9. + 48.).clamp(110., 320.))
}

impl Model {
    /// An empty grid. The data may have more columns than these; they are not
    /// shown.
    pub fn new(columns: &[ColumnInfo]) -> Self {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let columns: Vec<_> = columns
            .iter()
            .map(|info| {
                let count = seen.entry(&info.name).or_default();
                *count += 1;
                let key = match *count {
                    1 => info.name.clone(),
                    count => format!("{} ({count})", info.name),
                };
                GridColumn {
                    info: info.clone(),
                    key: key.into(),
                }
            })
            .collect();
        let shown = columns.iter().enumerate().map(|(column, other)| Shown {
            column,
            width: default_width(&other.info),
        });
        Self {
            shown: shown.collect(),
            columns: Arc::new(columns),
            ..Self::default()
        }
    }

    /// Whether both have the same rows with the same values. Says no if that
    /// would take long to find out.
    pub fn is_same(&self, other: &Self) -> bool {
        fn same<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
            match (a, b) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (a, b) => a.is_none() && b.is_none(),
            }
        }
        Arc::ptr_eq(&self.columns, &other.columns)
            && self.data.rows == other.data.rows
            && Arc::ptr_eq(&self.replaced, &other.replaced)
            && same(&self.all, &other.all)
            && same(&self.order, &other.order)
            && Arc::ptr_eq(&self.edits, &other.edits)
    }

    pub fn push(&mut self, batch: RowBatch) {
        let first = self.data.rows as u32;
        for rows in [&mut self.all, &mut self.order].into_iter().flatten() {
            Arc::make_mut(rows).extend(first..first + batch.rows() as u32);
        }
        self.data.push(batch);
    }

    /// Rows that were read, shown or not.
    pub fn loaded(&self) -> usize {
        self.data.rows
    }

    /// Rows there are, whether they are shown or not.
    pub fn existing(&self) -> usize {
        self.all.as_ref().map_or(self.data.rows, |all| all.len())
    }

    /// Rows on the screen, new ones included.
    pub fn rows(&self) -> usize {
        let read = self.order.as_ref().map(|order| order.len());
        read.unwrap_or_else(|| self.existing()) + self.edits.new_rows().len()
    }

    /// Whether only some of the rows are shown.
    pub fn is_filtered(&self) -> bool {
        let shown = self.order.as_ref();
        shown.is_some_and(|order| order.len() < self.existing())
    }

    /// The rows on the screen that were read, unless it is simply all.
    fn listed(&self) -> Option<&Arc<Vec<u32>>> {
        self.order.as_ref().or(self.all.as_ref())
    }

    pub fn row_id(&self, row: usize) -> Option<RowId> {
        let new = self.edits.new_rows();
        if let Some(row) = new.get(row) {
            return Some(RowId::New(row.id));
        }
        let row = row - new.len();
        match self.listed() {
            Some(order) => order.get(row).copied().map(RowId::Read),
            None => (row < self.data.rows).then_some(RowId::Read(row as u32)),
        }
    }

    /// Where a row is on the screen. Looks at all of them, so not for drawing.
    pub fn place(&self, id: RowId) -> Option<usize> {
        let new = self.edits.new_rows();
        match id {
            RowId::New(id) => new.iter().position(|row| row.id == id),
            RowId::Read(id) => {
                let place = match self.listed() {
                    Some(order) => order.iter().position(|row| *row == id)?,
                    None => id as usize,
                };
                Some(place + new.len())
            }
        }
    }

    /// A value as it was read, whatever the user did to it since. `column`
    /// can also be one that isn't shown.
    pub fn original(&self, row: u32, column: usize) -> Option<&str> {
        if !self.replaced.is_empty()
            && let Some(row) = self.replaced.get(&row)
        {
            return row.get(column)?.as_deref();
        }
        self.data.cell(row as usize, column)
    }

    /// The same with what it takes to write exactly this value again.
    pub fn stored(&self, row: u32, column: usize) -> Option<Stored> {
        if !self.replaced.is_empty()
            && let Some(row) = self.replaced.get(&row)
        {
            return row.get(column)?.clone();
        }
        self.data.stored(row as usize, column)
    }

    /// A cell as the user sees it, with what it takes to write exactly this
    /// value again.
    pub fn exact(&self, row: RowId, column: usize) -> otterbase_core::Cell<'_> {
        let text = self.cell(row, column).text();
        let storage = match (self.edits.value(row, column), row) {
            (Some(NewValue::Stored(value)), _) => value.storage,
            (Some(_), _) | (None, RowId::New(_)) => None,
            (None, RowId::Read(number)) => match self.replaced.get(&number) {
                Some(row) => row.get(column).and_then(|v| v.as_ref()?.storage),
                None => self.data.storage(number as usize, column),
            },
        };
        otterbase_core::Cell { text, storage }
    }

    /// A cell as the user sees it.
    pub fn cell(&self, row: RowId, column: usize) -> Cell<'_> {
        if !self.edits.is_empty()
            && let Some(value) = self.edits.value(row, column)
        {
            return Cell::of(value);
        }
        match row {
            RowId::Read(row) => self.original(row, column).map_or(Cell::Null, Cell::Text),
            RowId::New(_) => Cell::Default,
        }
    }

    pub fn is_changed(&self, row: RowId, column: usize) -> bool {
        !self.edits.is_empty() && self.edits.value(row, column).is_some()
    }

    /// Whether only the start of this value was read.
    pub fn is_cut(&self, row: RowId, column: usize) -> bool {
        match row {
            RowId::Read(number) => {
                self.is_cut_originally(number, column) && !self.is_changed(row, column)
            }
            RowId::New(_) => false,
        }
    }

    /// The same for the value that was read, whatever the user did to it.
    pub fn is_cut_originally(&self, row: u32, column: usize) -> bool {
        let flags = self.cut_flags.and_then(|flags| self.original(row, flags));
        flags.and_then(|flags| flags.as_bytes().get(column)) == Some(&b'1')
    }

    /// How many columns the data really has.
    fn width(&self) -> usize {
        self.data
            .batches
            .first()
            .map_or(self.columns.len(), |batch| batch.columns())
    }

    /// Puts other values in place of a row that was read.
    pub fn replace(&mut self, row: u32, mut values: Vec<Option<Stored>>) {
        values.resize(self.width(), None);
        Arc::make_mut(&mut self.replaced).insert(row, values.into());
    }

    /// Fills in a value of which only the start was read.
    pub fn complete(&mut self, row: u32, column: usize, value: Option<Stored>) {
        let mut values: Vec<_> = (0..self.width()).map(|ix| self.stored(row, ix)).collect();
        values[column] = value;
        if let Some(Some(flags)) = self.cut_flags.map(|flags| &mut values[flags]) {
            flags.text.replace_range(column..=column, "0");
        }
        self.replace(row, values);
    }

    /// Adds rows that were just saved in front of the others.
    pub fn add_saved(&mut self, rows: Vec<Vec<Option<Stored>>>) {
        let first = self.data.rows as u32;
        let width = self.width();
        let count = rows.len() as u32;
        let batch = RowBatch::from_stored(width, &rows);
        let new = first..first + count;
        self.all = Some(Arc::new(new.clone().chain(self.existing_rows()).collect()));
        if let Some(order) = &self.order {
            self.order = Some(Arc::new(new.chain(order.iter().copied()).collect()));
        }
        self.data.push(batch);
    }

    fn existing_rows(&self) -> Vec<u32> {
        match &self.all {
            Some(all) => all.to_vec(),
            None => (0..self.data.rows as u32).collect(),
        }
    }

    /// Stops showing these rows for good.
    pub fn remove(&mut self, rows: &[u32]) {
        if rows.is_empty() {
            return;
        }
        let gone: HashSet<_> = rows.iter().copied().collect();
        let mut all = self.existing_rows();
        all.retain(|row| !gone.contains(row));
        self.all = Some(Arc::new(all));
        if let Some(order) = &mut self.order {
            Arc::make_mut(order).retain(|row| !gone.contains(row));
        }
    }

    pub fn set_order(&mut self, order: Option<Vec<u32>>) {
        self.order = order.map(Arc::new);
    }

    pub fn column_by_key(&self, key: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|column| column.key.as_ref() == key)
    }

    pub fn category(&self, column: usize) -> TypeCategory {
        self.columns[column].info.category
    }

    pub fn output_column(&self, column: usize) -> OutputColumn {
        OutputColumn::from(&self.columns[column].info)
    }

    /// The order for the rows that meet the filter. `None` is all rows as they
    /// came. This takes a while for many rows.
    pub fn arrange(&self, filter: &Filter, sort: &[(usize, bool)]) -> Option<Vec<u32>> {
        if filter.conditions.is_empty() && sort.is_empty() {
            return None;
        }
        let mut rows: Vec<u32> = self
            .existing_rows()
            .into_iter()
            .filter(|row| {
                filter.matches(|key| {
                    let column = self.column_by_key(key)?;
                    Some((self.category(column), self.original(*row, column)))
                })
            })
            .collect();
        // The one that counts most goes last, since sorting keeps the order
        // of equal rows.
        for (column, descending) in sort.iter().rev() {
            let category = self.category(*column);
            let mut keyed: Vec<_> = rows
                .iter()
                .map(|row| {
                    let text = self.original(*row, *column);
                    // NULL counts as the largest, as in Postgres.
                    let key = text.map(|text| SortKey::new(category, text));
                    (key.is_none(), key, *row)
                })
                .collect();
            keyed.sort_by(|a, b| {
                let ordering = (a.0, &a.1).cmp(&(b.0, &b.1));
                match descending {
                    true => ordering.reverse(),
                    false => ordering,
                }
            });
            rows = keyed.into_iter().map(|(_, _, row)| row).collect();
        }
        Some(rows)
    }

    /// A cell as it would be written.
    pub fn value(&self, row: RowId, column: usize) -> NewValue {
        if !self.edits.is_empty()
            && let Some(value) = self.edits.value(row, column)
        {
            return value.clone();
        }
        match row {
            RowId::Read(row) => match self.stored(row, column) {
                Some(value) if value.storage.is_some() => NewValue::Stored(value),
                Some(value) => NewValue::Text(value.text),
                None => NewValue::Null,
            },
            RowId::New(_) => NewValue::Default,
        }
    }

    /// The values of a row as a new one would get them, for duplicating.
    pub fn values(&self, row: RowId, columns: &[usize]) -> BTreeMap<usize, NewValue> {
        columns
            .iter()
            .filter_map(|column| match self.value(row, *column) {
                NewValue::Default => None,
                value => Some((*column, value)),
            })
            .collect()
    }

    pub fn hidden(&self) -> Vec<usize> {
        let is_shown = |column: &usize| self.shown.iter().any(|shown| shown.column == *column);
        (0..self.columns.len())
            .filter(|column| !is_shown(column))
            .collect()
    }

    /// Hides the column at this place, unless it is the last one.
    pub fn hide(&mut self, place: usize) {
        if self.shown.len() > 1 && place < self.shown.len() {
            self.shown.remove(place);
            if place < self.frozen {
                self.frozen -= 1;
            }
        }
    }

    /// Shows a column again, next to those it came with.
    pub fn show(&mut self, column: usize) {
        if self.shown.iter().any(|shown| shown.column == column) {
            return;
        }
        let place = self.shown[self.frozen..]
            .iter()
            .position(|shown| shown.column > column)
            .map_or(self.shown.len(), |place| place + self.frozen);
        let width = default_width(&self.columns[column].info);
        self.shown.insert(place, Shown { column, width });
    }

    pub fn move_column(&mut self, from: usize, to: usize) {
        if from < self.shown.len() && to < self.shown.len() {
            let column = self.shown.remove(from);
            self.shown.insert(to, column);
        }
    }

    /// Puts a column behind the frozen ones and freezes it, or lets it go.
    pub fn toggle_frozen(&mut self, place: usize) {
        if place < self.frozen {
            self.frozen -= 1;
            self.move_column(place, self.frozen);
        } else {
            self.move_column(place, self.frozen);
            self.frozen += 1;
        }
    }

    /// Takes over how the columns of another grid were arranged, as far as
    /// they are the same, and says whether they are.
    pub fn arrange_columns_like(&mut self, other: &Self) -> bool {
        let same = self.columns.len() == other.columns.len()
            && self
                .columns
                .iter()
                .zip(other.columns.iter())
                .all(|(a, b)| a.key == b.key && a.info.type_id == b.info.type_id);
        if same {
            self.shown = other.shown.clone();
            self.frozen = other.frozen;
        }
        same
    }
}

#[cfg(test)]
mod tests {
    use otterbase_core::data::{Condition, Operator};

    use super::*;

    fn model(rows: &[[Option<&str>; 2]]) -> Model {
        let column = |name: &str, category| ColumnInfo {
            name: name.into(),
            category,
            ..ColumnInfo::default()
        };
        let mut model = Model::new(&[
            column("n", TypeCategory::Number),
            column("t", TypeCategory::Text),
        ]);
        for chunk in rows.chunks(2) {
            model.push(RowBatch::from_rows(2, chunk.iter().copied()));
        }
        model
    }

    const ROWS: [[Option<&str>; 2]; 5] = [
        [Some("10"), Some("b")],
        [Some("9"), Some("a")],
        [None, Some("a")],
        [Some("9.0"), None],
        [Some("-1"), Some("c")],
    ];

    fn numbers(model: &Model) -> Vec<&str> {
        (0..model.rows())
            .map(|row| {
                model
                    .cell(model.row_id(row).unwrap(), 0)
                    .text()
                    .unwrap_or("-")
            })
            .collect()
    }

    #[test]
    fn sorts_and_filters_what_is_loaded() {
        let mut model = model(&ROWS);
        let none = Filter::default();
        assert_eq!(model.arrange(&none, &[]), None);
        model.set_order(model.arrange(&none, &[(0, false)]));
        assert_eq!(numbers(&model), ["-1", "9", "9.0", "10", "-"]);
        model.set_order(model.arrange(&none, &[(1, false), (0, true)]));
        assert_eq!(numbers(&model), ["-", "9", "10", "-1", "9.0"]);
        let filter = Filter {
            conditions: vec![Condition::new("n", Operator::Is, "9")],
            ..Filter::default()
        };
        model.set_order(model.arrange(&filter, &[]));
        assert_eq!(numbers(&model), ["9", "9.0"]);
        assert!(model.is_filtered());
        // Rows that arrive later are shown until the filter runs again.
        model.push(RowBatch::from_rows(2, [[Some("5"), None]]));
        assert_eq!(numbers(&model), ["9", "9.0", "5"]);
        model.set_order(model.arrange(&none, &[]));
        assert_eq!(model.rows(), 6);
    }

    #[test]
    fn new_rows_come_first_and_saved_ones_stay_there() {
        let mut model = model(&ROWS);
        let mut edits = Edits::default();
        let value = NewValue::Text("7".into());
        edits.add_rows(vec![BTreeMap::from([(0, value)])]);
        edits.set([(RowId::Read(0), 0, Some(NewValue::Null))]);
        model.edits = Arc::new(edits);
        assert_eq!(numbers(&model), ["7", "-", "9", "-", "9.0", "-1"]);
        assert_eq!(model.cell(RowId::New(0), 1), Cell::Default);
        assert_eq!(model.original(0, 0), Some("10"));
        assert_eq!(model.place(RowId::Read(1)), Some(2));

        model.edits = Arc::default();
        model.add_saved(vec![vec![Some("7".into()), None]]);
        model.replace(0, vec![None, Some("x".into())]);
        model.remove(&[1, 4]);
        assert_eq!(numbers(&model), ["7", "-", "-", "9.0"]);
        assert_eq!(model.place(RowId::Read(5)), Some(0));
        assert_eq!(model.cell(RowId::Read(0), 1), Cell::Text("x"));
    }

    #[test]
    fn completes_values_that_were_cut() {
        let mut model = Model::new(&[ColumnInfo::default(), ColumnInfo::default()]);
        model.cut_flags = Some(2);
        model.push(RowBatch::from_rows(
            3,
            [[Some("a"), Some("start"), Some("01")]],
        ));
        let row = RowId::Read(0);
        assert!(!model.is_cut(row, 0) && model.is_cut(row, 1));
        model.complete(0, 1, Some("start and end".into()));
        assert!(!model.is_cut(row, 1));
        assert_eq!(model.cell(row, 1), Cell::Text("start and end"));
        assert_eq!(model.cell(row, 0), Cell::Text("a"));
    }

    #[test]
    fn arranges_columns() {
        let names = ["a", "b", "a", "c"];
        let columns = names.map(|name| ColumnInfo {
            name: name.into(),
            ..ColumnInfo::default()
        });
        let mut model = Model::new(&columns);
        assert_eq!(model.columns[2].key.as_ref(), "a (2)");
        let order =
            |model: &Model| -> Vec<_> { model.shown.iter().map(|shown| shown.column).collect() };
        model.toggle_frozen(2);
        assert_eq!((order(&model), model.frozen), (vec![2, 0, 1, 3], 1));
        model.hide(2);
        assert_eq!(model.hidden(), [1]);
        let mut same = Model::new(&columns);
        same.arrange_columns_like(&model);
        assert_eq!(order(&same), [2, 0, 3]);
        model.show(1);
        assert_eq!(order(&model), [2, 0, 1, 3]);
        model.toggle_frozen(0);
        assert_eq!((order(&model), model.frozen), (vec![2, 0, 1, 3], 0));
        for _ in 0..9 {
            model.hide(0);
        }
        assert_eq!(model.shown.len(), 1);
    }
}
