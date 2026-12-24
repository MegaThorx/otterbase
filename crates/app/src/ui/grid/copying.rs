//! Copying rows in many formats.

use gpui_kit::{component::menu::PopupMenu, *};
use otterbase_core::{
    Dialect, Stored,
    catalog::{Generated, ObjectName},
    data::{Format, OutputColumn, RowWriter, SqlTarget},
    driver,
};

use super::{GridView, Source, editing::CopiedCells, edits::RowId, model::Model};
use crate::{registry::Setting, ui};

/// Whether CSV, tables, and the like start with the names of the columns.
pub static COPY_NAMES: Setting<bool> = Setting::new("grid.copy_names", true);

/// Rows of one `INSERT` when several are copied.
const ROWS_PER_INSERT: usize = 100;

/// Up to so many cells, NULL survives being pasted into another grid.
const EXACT_CELLS: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyAs {
    Tsv,
    Csv,
    Json,
    Markdown,
    Insert,
    Update,
    InList,
}

impl CopyAs {
    const ALL: [Self; 7] = [
        Self::Tsv,
        Self::Csv,
        Self::Json,
        Self::Markdown,
        Self::Insert,
        Self::Update,
        Self::InList,
    ];

    fn title(self) -> &'static str {
        match self {
            Self::Tsv => "Tab-separated text",
            Self::Csv => "CSV",
            Self::Json => "JSON",
            Self::Markdown => "Markdown table",
            Self::Insert => "SQL INSERT",
            Self::Update => "SQL UPDATE",
            Self::InList => "SQL IN list",
        }
    }
}

/// Rows and columns to copy, ready for another thread.
struct Block {
    model: Model,
    rows: Vec<RowId>,
    columns: Vec<usize>,
}

impl Block {
    fn write(&self, format: Format, names: &[OutputColumn], dialect: &dyn Dialect) -> String {
        let mut writer = RowWriter::new(format, names, dialect);
        let mut out = String::new();
        writer.start(&mut out);
        let mut cells = Vec::with_capacity(self.columns.len());
        for row in &self.rows {
            cells.clear();
            let values = self.columns.iter();
            cells.extend(values.map(|column| self.model.exact(*row, *column)));
            writer.row(&mut out, &cells);
        }
        writer.finish(&mut out);
        // The end of the last line would only be in the way when pasting.
        out.truncate(out.trim_end_matches(['\r', '\n']).len());
        out
    }

    fn exact(&self) -> Option<CopiedCells> {
        (self.rows.len() * self.columns.len() <= EXACT_CELLS).then(|| {
            let cells = |row: &RowId| {
                let columns = self.columns.iter();
                let cell = |column: &usize| self.model.exact(*row, *column);
                columns
                    .map(|column| {
                        let value = cell(column);
                        Some(Stored::new(value.text?, value.storage))
                    })
                    .collect()
            };
            self.rows.iter().map(cells).collect()
        })
    }
}

/// How the format is written for these columns. It can add columns, such as
/// the key for an `UPDATE`, or leave out those that can't be written.
fn format(
    how: CopyAs,
    names: bool,
    columns: &mut Vec<usize>,
    source: Option<&Source>,
) -> Result<Format, SharedString> {
    let table = || match source {
        Some(source) => source.table().clone(),
        // The user has to put in the name.
        None => ObjectName::new("", "table_name"),
    };
    Ok(match how {
        CopyAs::Tsv => Format::tsv(names),
        CopyAs::Csv => Format::csv(names),
        CopyAs::Json => Format::Json { names: true },
        CopyAs::Markdown => Format::Markdown { header: names },
        CopyAs::InList => {
            if columns.len() != 1 {
                return Err("Select cells of a single column for an IN list.".into());
            }
            Format::InList
        }
        CopyAs::Insert => {
            let mut target = SqlTarget::new(table());
            if let Some(source) = source {
                columns.retain(|column| {
                    source.column(*column).is_some_and(|known| {
                        !matches!(
                            known.generated,
                            Generated::Stored(_) | Generated::Virtual(_)
                        )
                    })
                });
                target.overrides_identity = columns.iter().any(|column| {
                    let known = source.column(*column);
                    known.is_some_and(|known| known.generated == Generated::IdentityAlways)
                });
            }
            if columns.is_empty() {
                return Err("The database computes these columns by itself.".into());
            }
            Format::Insert {
                table: target,
                rows_per_statement: ROWS_PER_INSERT,
            }
        }
        CopyAs::Update => {
            let source = source.ok_or("An UPDATE needs rows of a single table.")?;
            let keys = &source.details.keys;
            let key = keys.iter().find_map(|key| {
                let places: Option<Vec<_>> = key.iter().map(|name| source.place(name)).collect();
                Some((key.clone(), places?))
            });
            let (key, places) = key.ok_or("An UPDATE needs the key of the table.")?;
            columns.retain(|column| {
                let known = source.column(*column);
                places.contains(column)
                    || known.is_some_and(|known| {
                        matches!(
                            known.generated,
                            Generated::No | Generated::IdentityByDefault
                        )
                    })
            });
            if columns.iter().all(|column| places.contains(column)) {
                return Err("Select a column besides the key for an UPDATE.".into());
            }
            for place in places.into_iter().rev() {
                if !columns.contains(&place) {
                    columns.insert(0, place);
                }
            }
            Format::Update {
                table: SqlTarget::new(table()),
                key,
            }
        }
    })
}

impl GridView {
    /// Copies the selected cells the way spreadsheets do.
    pub fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_as(CopyAs::Tsv, false, window, cx);
    }

    /// Copies the columns and rows that are at least partly selected.
    pub fn copy_as(
        &mut self,
        how: CopyAs,
        names: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let grid = self.grid(cx);
        let model = &grid.model;
        let places = grid.selection.columns(model.shown.len());
        let mut columns: Vec<_> = places
            .into_iter()
            .map(|place| model.shown[place].column)
            .collect();
        let rows = self.selected_rows(cx);
        if rows.is_empty() || columns.is_empty() {
            return self.refuse("Select the cells to copy first.", cx);
        }
        let format = match format(how, names, &mut columns, self.source.as_ref()) {
            Ok(format) => format,
            Err(why) => return self.refuse(why, cx),
        };
        let dialect = self.source.as_ref().map(|source| source.dialect);
        let cells = match model.cut_flags {
            Some(_) => rows
                .iter()
                .flat_map(|row| columns.iter().map(|column| (*row, *column)))
                .filter(|(row, column)| model.is_cut(*row, *column))
                .collect(),
            None => Vec::new(),
        };
        self.with_whole_values(cells, window, cx, move |this, _, cx| {
            let model = this.model(cx);
            // Names that SQL refers to are those of the table.
            let names: Vec<_> = columns
                .iter()
                .map(|column| {
                    let mut name = model.output_column(*column);
                    let source = this.source.as_ref();
                    let known = source.and_then(|source| source.column(*column));
                    if let (CopyAs::Insert | CopyAs::Update, Some(known)) = (how, known) {
                        name.name = known.name.clone();
                    }
                    name
                })
                .collect();
            let block = Block {
                model: model.clone(),
                rows,
                columns,
            };
            let status = match (block.rows.len(), block.columns.len()) {
                (1, 1) => "Copied the cell.".to_owned(),
                (rows, _) => format!("Copied {}.", ui::count(rows, "row", "rows")),
            };
            let written = cx.background_spawn(async move {
                let is_single = block.rows.len() == 1 && block.columns.len() == 1;
                if how == CopyAs::Tsv && is_single {
                    // One value is copied as it is, without any quotes.
                    let text = block.model.cell(block.rows[0], block.columns[0]).text();
                    return (text.unwrap_or_default().to_owned(), block.exact());
                }
                let exact = match format {
                    Format::Delimited { header: false, .. } => block.exact(),
                    _ => None,
                };
                // Only SQL is different from one database to the other, and
                // that needs a source or is meant for any.
                let Some(dialect) = dialect.or_else(|| {
                    let any = driver::ALL.first()?;
                    Some(any.dialect())
                }) else {
                    return (String::new(), None);
                };
                (block.write(format, &names, dialect), exact)
            });
            cx.spawn(async move |this, cx| {
                let (text, exact) = written.await;
                let _ = this.update(cx, |this, cx| {
                    cx.write_to_clipboard(match exact {
                        Some(cells) => ClipboardItem::new_string_with_json_metadata(text, cells),
                        None => ClipboardItem::new_string(text),
                    });
                    this.set_status(status, false, cx);
                });
            })
            .detach();
        });
    }

    /// The formats as a menu.
    pub(super) fn copy_menu(view: WeakEntity<Self>, mut menu: PopupMenu, cx: &App) -> PopupMenu {
        use gpui_kit::component::menu::PopupMenuItem;
        let names = COPY_NAMES.get(cx);
        for how in CopyAs::ALL {
            if how == CopyAs::Insert {
                menu = menu.separator();
            }
            let view = view.clone();
            menu = menu.item(
                PopupMenuItem::new(how.title()).on_click(move |_, window, cx| {
                    let _ = view.update(cx, |view, cx| view.copy_as(how, names, window, cx));
                }),
            );
        }
        menu.separator().item(
            PopupMenuItem::new("With column names")
                .checked(names)
                .on_click(move |_, _, cx| COPY_NAMES.set(!names, cx)),
        )
    }
}
