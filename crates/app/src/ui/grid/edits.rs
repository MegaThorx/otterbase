use std::collections::{BTreeMap, BTreeSet, HashMap};

use otterbase_core::data::NewValue;

/// A row, whatever place it has on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RowId {
    /// The place among the rows that were read.
    Read(u32),
    /// Added here and not saved yet.
    New(u32),
}

/// A row that isn't saved yet. Columns without a value get their default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewRow {
    pub id: u32,
    pub values: BTreeMap<usize, NewValue>,
}

/// What the user changed and didn't save yet, with undo and redo.
#[derive(Clone, Debug, Default)]
pub struct Edits {
    changed: HashMap<u32, BTreeMap<usize, NewValue>>,
    deleted: BTreeSet<u32>,
    /// In the order they are shown in, above all others.
    new: Vec<NewRow>,
    next_id: u32,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

/// What one undo takes back.
type Step = Vec<Edit>;

/// One change that knows how to undo itself.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    Value {
        row: RowId,
        column: usize,
        before: Option<NewValue>,
        after: Option<NewValue>,
    },
    Add {
        at: usize,
        row: NewRow,
    },
    Remove {
        at: usize,
        row: NewRow,
    },
    Delete(u32),
    Keep(u32),
}

impl Edit {
    fn inverse(self) -> Self {
        match self {
            Self::Value {
                row,
                column,
                before,
                after,
            } => Self::Value {
                row,
                column,
                before: after,
                after: before,
            },
            Self::Add { at, row } => Self::Remove { at, row },
            Self::Remove { at, row } => Self::Add { at, row },
            Self::Delete(row) => Self::Keep(row),
            Self::Keep(row) => Self::Delete(row),
        }
    }
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.deleted.is_empty() && self.new.is_empty()
    }

    /// How many rows are different.
    pub fn count(&self) -> usize {
        let changed = self
            .changed
            .keys()
            .filter(|row| !self.deleted.contains(row));
        changed.count() + self.deleted.len() + self.new.len()
    }

    pub fn new_rows(&self) -> &[NewRow] {
        &self.new
    }

    pub fn deleted(&self) -> impl Iterator<Item = u32> + '_ {
        self.deleted.iter().copied()
    }

    pub fn is_deleted(&self, row: RowId) -> bool {
        matches!(row, RowId::Read(row) if self.deleted.contains(&row))
    }

    /// Rows with new values that aren't also deleted, in order.
    pub fn changed(&self) -> Vec<(u32, &BTreeMap<usize, NewValue>)> {
        let mut rows: Vec<_> = self
            .changed
            .iter()
            .filter(|(row, _)| !self.deleted.contains(row))
            .map(|(row, values)| (*row, values))
            .collect();
        rows.sort_unstable_by_key(|(row, _)| *row);
        rows
    }

    /// The value the user gave a cell, if any.
    pub fn value(&self, row: RowId, column: usize) -> Option<&NewValue> {
        match row {
            RowId::Read(row) => self.changed.get(&row)?.get(&column),
            RowId::New(id) => {
                let row = self.new.iter().find(|row| row.id == id)?;
                row.values.get(&column)
            }
        }
    }

    /// Gives cells other values. `None` takes a value back. All of it is one
    /// step for undo.
    pub fn set(&mut self, values: impl IntoIterator<Item = (RowId, usize, Option<NewValue>)>) {
        let mut step = Step::new();
        for (row, column, after) in values {
            let before = self.value(row, column).cloned();
            if before != after {
                let edit = Edit::Value {
                    row,
                    column,
                    before,
                    after,
                };
                self.apply(edit.clone());
                step.push(edit);
            }
        }
        self.remember(step);
    }

    /// Adds rows below the new rows there are, and returns their ids.
    pub fn add_rows(&mut self, rows: Vec<BTreeMap<usize, NewValue>>) -> Vec<RowId> {
        let mut step = Step::new();
        let mut ids = Vec::new();
        for values in rows {
            let row = NewRow {
                id: self.next_id,
                values,
            };
            self.next_id += 1;
            ids.push(RowId::New(row.id));
            let edit = Edit::Add {
                at: self.new.len(),
                row,
            };
            self.apply(edit.clone());
            step.push(edit);
        }
        self.remember(step);
        ids
    }

    /// Marks rows for deletion. New ones simply disappear.
    pub fn delete_rows(&mut self, rows: impl IntoIterator<Item = RowId>) {
        let mut step = Step::new();
        for row in rows {
            let edit = match row {
                RowId::Read(row) if self.deleted.contains(&row) => continue,
                RowId::Read(row) => Edit::Delete(row),
                RowId::New(id) => {
                    let Some(at) = self.new.iter().position(|row| row.id == id) else {
                        continue;
                    };
                    let row = self.new[at].clone();
                    Edit::Remove { at, row }
                }
            };
            self.apply(edit.clone());
            step.push(edit);
        }
        self.remember(step);
    }

    /// Takes back everything about these rows.
    pub fn revert_rows(&mut self, rows: impl IntoIterator<Item = RowId>) {
        let mut step = Step::new();
        for row in rows {
            let RowId::Read(number) = row else {
                continue;
            };
            if self.deleted.contains(&number) {
                step.push(Edit::Keep(number));
            }
            for (column, value) in self.changed.get(&number).into_iter().flatten() {
                step.push(Edit::Value {
                    row,
                    column: *column,
                    before: Some(value.clone()),
                    after: None,
                });
            }
        }
        for edit in &step {
            self.apply(edit.clone());
        }
        self.remember(step);
    }

    /// Drops everything about these rows. This can't be undone, because the
    /// rows aren't any more what they were.
    pub fn forget(&mut self, rows: &[RowId]) {
        for row in rows {
            if let RowId::Read(row) = row {
                self.changed.remove(row);
                self.deleted.remove(row);
            }
        }
        let concerns = |edit: &Edit| match edit {
            Edit::Value { row, .. } => rows.contains(row),
            Edit::Delete(row) | Edit::Keep(row) => rows.contains(&RowId::Read(*row)),
            Edit::Add { .. } | Edit::Remove { .. } => false,
        };
        for step in self.undo.iter_mut().chain(&mut self.redo) {
            step.retain(|edit| !concerns(edit));
        }
        self.undo.retain(|step| !step.is_empty());
        self.redo.retain(|step| !step.is_empty());
    }

    fn remember(&mut self, step: Step) {
        if !step.is_empty() {
            self.undo.push(step);
            self.redo.clear();
        }
    }

    fn apply(&mut self, edit: Edit) {
        match edit {
            Edit::Value {
                row: RowId::Read(row),
                column,
                after,
                ..
            } => {
                let values = self.changed.entry(row).or_default();
                match after {
                    Some(value) => drop(values.insert(column, value)),
                    None => drop(values.remove(&column)),
                }
                if values.is_empty() {
                    self.changed.remove(&row);
                }
            }
            Edit::Value {
                row: RowId::New(id),
                column,
                after,
                ..
            } => {
                if let Some(row) = self.new.iter_mut().find(|row| row.id == id) {
                    match after {
                        Some(value) => drop(row.values.insert(column, value)),
                        None => drop(row.values.remove(&column)),
                    }
                }
            }
            Edit::Add { at, row } => self.new.insert(at.min(self.new.len()), row),
            Edit::Remove { row, .. } => self.new.retain(|other| other.id != row.id),
            Edit::Delete(row) => drop(self.deleted.insert(row)),
            Edit::Keep(row) => drop(self.deleted.remove(&row)),
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) {
        if let Some(step) = self.undo.pop() {
            for edit in step.iter().rev() {
                self.apply(edit.clone().inverse());
            }
            self.redo.push(step);
        }
    }

    pub fn redo(&mut self) {
        if let Some(step) = self.redo.pop() {
            for edit in &step {
                self.apply(edit.clone());
            }
            self.undo.push(step);
        }
    }

    /// Forgets everything, once it is saved or not wanted any more. The ids of
    /// new rows aren't used again.
    pub fn clear(&mut self) {
        *self = Self {
            next_id: self.next_id,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Option<NewValue> {
        Some(NewValue::Text(text.into()))
    }

    #[test]
    fn undoes_and_redoes_steps() {
        let mut edits = Edits::default();
        let (a, b) = (RowId::Read(1), RowId::Read(2));
        edits.set([(a, 0, text("x")), (b, 0, text("y"))]);
        edits.set([(a, 0, text("z"))]);
        edits.delete_rows([b]);
        assert_eq!(edits.count(), 2);
        assert_eq!(edits.changed().len(), 1);
        edits.undo();
        edits.undo();
        assert_eq!(edits.value(a, 0), text("x").as_ref());
        assert!(!edits.is_deleted(b));
        edits.undo();
        assert!(edits.is_empty() && !edits.can_undo());
        edits.redo();
        edits.redo();
        assert_eq!(edits.value(a, 0), text("z").as_ref());
        // Something new ends what could be done again.
        edits.set([(a, 1, Some(NewValue::Null))]);
        assert!(!edits.can_redo());
    }

    #[test]
    fn setting_nothing_new_is_no_step() {
        let mut edits = Edits::default();
        edits.set([(RowId::Read(1), 0, None)]);
        assert!(!edits.can_undo() && edits.is_empty());
        edits.set([(RowId::Read(1), 0, text("x"))]);
        edits.set([(RowId::Read(1), 0, None)]);
        assert!(edits.is_empty() && edits.can_undo());
    }

    #[test]
    fn new_rows_come_back_where_they_were() {
        let mut edits = Edits::default();
        let ids = edits.add_rows(vec![BTreeMap::new(), BTreeMap::new(), BTreeMap::new()]);
        edits.set([(ids[1], 4, text("x"))]);
        edits.delete_rows([ids[0], ids[1]]);
        assert_eq!(edits.new_rows().len(), 1);
        edits.undo();
        let order: Vec<_> = edits
            .new_rows()
            .iter()
            .map(|row| RowId::New(row.id))
            .collect();
        assert_eq!(order, ids);
        assert_eq!(edits.value(ids[1], 4), text("x").as_ref());
        edits.clear();
        assert_ne!(edits.add_rows(vec![BTreeMap::new()])[0], ids[0]);
    }

    #[test]
    fn forgotten_rows_stay_out_of_undo() {
        let mut edits = Edits::default();
        let (a, b) = (RowId::Read(1), RowId::Read(2));
        edits.set([(a, 0, text("x")), (b, 0, text("y"))]);
        edits.delete_rows([a]);
        edits.forget(&[a]);
        assert_eq!(edits.count(), 1);
        edits.undo();
        assert!(edits.is_empty() && !edits.can_undo());
    }

    #[test]
    fn reverting_rows_can_be_undone() {
        let mut edits = Edits::default();
        let row = RowId::Read(7);
        edits.set([(row, 0, text("x")), (row, 1, text("y"))]);
        edits.delete_rows([row]);
        edits.revert_rows([row]);
        assert!(edits.is_empty());
        edits.undo();
        assert!(edits.is_deleted(row));
        assert_eq!(edits.value(row, 1), text("y").as_ref());
    }
}
