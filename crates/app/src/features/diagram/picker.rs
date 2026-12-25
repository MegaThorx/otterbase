//! A dialog to choose tables for a diagram.

use std::collections::BTreeSet;

use gpui_kit::{
    assets::IconName,
    component::{
        Icon,
        checkbox::Checkbox,
        input::{InputEvent, InputState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::{ObjectName, RelationKind},
    diagram::Graph,
};
use uuid::Uuid;

use crate::{
    state::State,
    ui::{self, ActiveLook as _, Letters as _},
};

struct Picker {
    connection: Uuid,
    /// Those that are in the diagram already.
    present: BTreeSet<ObjectName>,
    chosen: BTreeSet<ObjectName>,
    filter: Entity<InputState>,
    rows: Vec<ObjectName>,
    /// Whether the user tried to add nothing.
    is_missing: bool,
    _changes: [Subscription; 2],
}

/// Lets the user choose among all tables that aren't in `graph`.
pub fn choose(
    connection: Uuid,
    graph: &Graph,
    done: impl Fn(BTreeSet<ObjectName>, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let present = graph
        .tables
        .iter()
        .map(|table| table.name.clone())
        .collect();
    let catalogs = State::global(cx).catalogs.clone();
    catalogs.update(cx, |catalogs, cx| catalogs.want_all(connection, cx));
    let picker = cx.new(|cx| {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Find a table"));
        let mut picker = Picker {
            connection,
            present,
            chosen: BTreeSet::new(),
            rows: Vec::new(),
            is_missing: false,
            _changes: [
                cx.subscribe(&filter, |this: &mut Picker, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.fill(cx);
                    }
                }),
                cx.subscribe(&catalogs, |this, _, _, cx| this.fill(cx)),
            ],
            filter,
        };
        picker.fill(cx);
        picker
    });
    let filter = picker.read(cx).filter.clone();
    let done = std::rc::Rc::new(done);
    ui::open_dialog(window, cx, move |dialog, _, _| {
        let (chosen, done) = (picker.clone(), done.clone());
        dialog
            .title("Add tables")
            .w(px(480.))
            .child(picker.clone())
            .footer(ui::dialog_footer("Add"))
            .on_ok(move |_, window, cx| {
                let tables = chosen.read(cx).chosen.clone();
                if tables.is_empty() {
                    // Enter in the search doesn't say which of them.
                    chosen.update(cx, |picker, cx| {
                        picker.is_missing = true;
                        cx.notify();
                    });
                    return false;
                }
                done(tables, window, cx);
                true
            })
    });
    filter.update(cx, |filter, cx| filter.focus(window, cx));
    ui::hold_focus(window, cx);
}

impl Picker {
    fn fill(&mut self, cx: &mut Context<Self>) {
        let text = self.filter.read(cx).value().trim().to_lowercase();
        let catalog = State::global(cx).catalogs.read(cx).catalog(self.connection);
        let mut rows = Vec::new();
        for schema in catalog.iter().flat_map(|catalog| &catalog.schemas) {
            if schema.system {
                continue;
            }
            for relation in &schema.relations {
                let is_table = matches!(
                    relation.kind,
                    RelationKind::Table
                        | RelationKind::PartitionedTable
                        | RelationKind::ForeignTable
                );
                if !is_table || relation.partition_of.is_some() {
                    continue;
                }
                let name = ObjectName::new(schema.name.clone(), relation.name.clone());
                if !self.present.contains(&name) && name.to_string().to_lowercase().contains(&text)
                {
                    rows.push(name);
                }
            }
        }
        self.rows = rows;
        cx.notify();
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let table = self.rows[ix].clone();
        let is_chosen = self.chosen.contains(&table);
        let label = table.to_string();
        ui::list_row(ix, is_chosen, cx)
            .cursor_pointer()
            .child(
                Checkbox::new("chosen")
                    .checked(is_chosen)
                    .accessibility_label(SharedString::from(label.clone())),
            )
            .child(
                Icon::new(IconName::Table2)
                    .size(ui::size(15.))
                    .text_color(cx.look().rows),
            )
            .child(div().min_w_0().truncate().child(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.chosen.remove(&table) {
                    this.chosen.insert(table.clone());
                }
                cx.notify();
            }))
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_reading = State::global(cx)
            .catalogs
            .read(cx)
            .is_reading(self.connection);
        let quiet = cx.look().quiet;
        let hint = self.rows.is_empty().then(|| {
            div()
                .p(ui::size(12.))
                .body()
                .text_color(quiet)
                .child(match is_reading {
                    true => "Reading the tables…",
                    false => "There are no other tables with this name.",
                })
        });
        let color = match self.is_missing && self.chosen.is_empty() {
            true => cx.look().danger,
            false => quiet,
        };
        let count = match self.chosen.len() {
            0 if self.is_missing => "Choose at least one table".to_owned(),
            0 => "None chosen".to_owned(),
            count => format!("{} chosen", ui::count(count, "table", "tables")),
        };
        v_flex()
            .gap(ui::size(10.))
            .child(ui::search_field(&self.filter, cx))
            .child(
                div().h(px(320.)).children(hint).child(
                    uniform_list(
                        "tables",
                        self.rows.len(),
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            let range = range.start..range.end.min(this.rows.len());
                            range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .size_full(),
                ),
            )
            .child(div().small_text().text_color(color).child(count))
    }
}
