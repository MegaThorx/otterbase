use std::ops::RangeInclusive;

/// A rectangle of cells, by their places on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub first_row: usize,
    pub last_row: usize,
    pub first_column: usize,
    pub last_column: usize,
}

impl Block {
    fn between(a: (usize, usize), b: (usize, usize)) -> Self {
        Self {
            first_row: a.0.min(b.0),
            last_row: a.0.max(b.0),
            first_column: a.1.min(b.1),
            last_column: a.1.max(b.1),
        }
    }

    pub fn contains(&self, row: usize, column: usize) -> bool {
        self.rows().contains(&row) && (self.first_column..=self.last_column).contains(&column)
    }

    pub fn rows(&self) -> RangeInclusive<usize> {
        self.first_row..=self.last_row
    }
}

/// What a selection is made of. It decides how it grows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unit {
    #[default]
    Cells,
    Rows,
    Columns,
}

/// The selected cells. Columns are counted as shown, without the row numbers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// Finished blocks. The one that still changes lies between `anchor` and
    /// `head`.
    blocks: Vec<Block>,
    current: Option<Current>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Current {
    unit: Unit,
    anchor: (usize, usize),
    head: (usize, usize),
}

/// Stands for the end, wherever that is.
const END: usize = usize::MAX;

impl Current {
    fn block(&self) -> Block {
        let mut block = Block::between(self.anchor, self.head);
        match self.unit {
            Unit::Cells => {}
            Unit::Rows => (block.first_column, block.last_column) = (0, END),
            Unit::Columns => (block.first_row, block.last_row) = (0, END),
        }
        block
    }
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.current.is_none()
    }

    /// The cell the keyboard moves from, and that viewers show.
    pub fn head(&self) -> Option<(usize, usize)> {
        self.current.map(|current| current.head)
    }

    pub fn unit(&self) -> Unit {
        self.current.map(|current| current.unit).unwrap_or_default()
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Selects only this.
    pub fn select(&mut self, unit: Unit, row: usize, column: usize) {
        self.blocks.clear();
        self.start(unit, row, column);
    }

    /// Selects this as well.
    pub fn add(&mut self, unit: Unit, row: usize, column: usize) {
        if let Some(current) = self.current.take() {
            self.blocks.push(current.block());
        }
        self.start(unit, row, column);
    }

    fn start(&mut self, unit: Unit, row: usize, column: usize) {
        self.current = Some(Current {
            unit,
            anchor: (row, column),
            head: (row, column),
        });
    }

    /// Stretches the latest block to this cell.
    pub fn extend(&mut self, row: usize, column: usize) {
        match &mut self.current {
            Some(current) => current.head = (row, column),
            None => self.start(Unit::Cells, row, column),
        }
    }

    pub fn select_all(&mut self) {
        self.blocks.clear();
        let head = self.head().unwrap_or_default();
        self.blocks.push(Block {
            first_row: 0,
            last_row: END,
            first_column: 0,
            last_column: END,
        });
        self.start(Unit::Cells, head.0, head.1);
    }

    /// Blocks can overlap.
    fn all(&self) -> impl Iterator<Item = Block> + '_ {
        let current = self.current.iter().map(Current::block);
        self.blocks.iter().copied().chain(current)
    }

    pub fn contains(&self, row: usize, column: usize) -> bool {
        self.all().any(|block| block.contains(row, column))
    }

    /// Whether any cell of this row is selected.
    pub fn touches_row(&self, row: usize) -> bool {
        self.all().any(|block| block.rows().contains(&row))
    }

    pub fn touches_column(&self, column: usize) -> bool {
        self.all()
            .any(|block| (block.first_column..=block.last_column).contains(&column))
    }

    /// The selected rows, in order, for a grid of this many rows.
    pub fn rows(&self, rows: usize) -> Vec<usize> {
        let mut ranges: Vec<_> = self
            .all()
            .filter(|block| block.first_row < rows)
            .map(|block| (block.first_row, block.last_row.min(rows.saturating_sub(1))))
            .collect();
        ranges.sort_unstable();
        let mut found = Vec::new();
        let mut next = 0;
        for (first, last) in ranges {
            found.extend(first.max(next)..=last);
            next = next.max(last + 1);
        }
        found
    }

    /// The selected columns, in order.
    pub fn columns(&self, columns: usize) -> Vec<usize> {
        (0..columns).filter(|ix| self.touches_column(*ix)).collect()
    }

    /// Whether more than one cell is selected.
    pub fn is_range(&self, rows: usize, columns: usize) -> bool {
        self.count(rows, columns) > 1
    }

    /// How many cells are selected, counting overlaps twice.
    pub fn count(&self, rows: usize, columns: usize) -> usize {
        let blocks = self.all().map(|block| {
            let count = |first: usize, last: usize, size: usize| {
                size.min(last.saturating_add(1)).saturating_sub(first)
            };
            count(block.first_row, block.last_row, rows)
                * count(block.first_column, block.last_column, columns)
        });
        blocks.sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_and_adds() {
        let mut selection = Selection::default();
        assert_eq!(selection.head(), None);
        selection.select(Unit::Cells, 5, 2);
        selection.extend(3, 4);
        assert!(selection.contains(4, 3) && !selection.contains(2, 3));
        assert_eq!(selection.head(), Some((3, 4)));
        assert_eq!(selection.count(100, 10), 9);
        selection.add(Unit::Cells, 8, 0);
        assert_eq!(selection.rows(100), [3, 4, 5, 8]);
        assert_eq!(selection.columns(10), [0, 2, 3, 4]);
        assert!(!selection.contains(8, 2));
        selection.select(Unit::Cells, 0, 0);
        assert!(!selection.is_range(100, 10));
    }

    #[test]
    fn whole_rows_and_columns() {
        let mut selection = Selection::default();
        selection.select(Unit::Rows, 2, 0);
        selection.extend(4, 0);
        assert!(selection.contains(3, 99));
        assert_eq!(selection.rows(4), [2, 3]);
        assert_eq!(selection.count(4, 3), 6);
        selection.select(Unit::Columns, 0, 1);
        assert_eq!(selection.columns(3), [1]);
        assert_eq!(selection.rows(3), [0, 1, 2]);
        selection.select_all();
        assert_eq!(selection.head(), Some((0, 1)));
        assert_eq!(selection.rows(3).len(), 3);
        assert!(selection.contains(1_000_000, 0));
        assert!(selection.rows(0).is_empty());
    }

    #[test]
    fn overlapping_blocks_name_each_row_once() {
        let mut selection = Selection::default();
        selection.select(Unit::Rows, 1, 0);
        selection.extend(5, 0);
        selection.add(Unit::Rows, 3, 0);
        selection.extend(7, 0);
        selection.add(Unit::Rows, 0, 0);
        assert_eq!(selection.rows(100), [0, 1, 2, 3, 4, 5, 6, 7]);
    }
}
