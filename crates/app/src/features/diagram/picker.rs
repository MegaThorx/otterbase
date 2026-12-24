//! A dialog to choose tables for a diagram.

use std::collections::BTreeSet;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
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

use crate::{state::State, ui};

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
    window.open_dialog(cx, move |dialog, _, _| {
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
        let hover = cx.theme().list_hover;
        let label = table.to_string();
        h_flex()
            .id(ix)
            .h(px(28.))
            .w_full()
            .px_2()
            .gap_2()
            .text_sm()
            .cursor_pointer()
            .rounded(cx.theme().radius)
            .hover(|this| this.bg(hover))
            .child(
                Checkbox::new("chosen")
                    .checked(is_chosen)
                    .accessibility_label(SharedString::from(label.clone())),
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
        let muted = cx.theme().muted_foreground;
        let hint = self.rows.is_empty().then(|| {
            div()
                .p_3()
                .text_sm()
                .text_color(muted)
                .child(match is_reading {
                    true => "Reading the tables…",
                    false => "There are no other tables with this name.",
                })
        });
        let color = match self.is_missing && self.chosen.is_empty() {
            true => cx.theme().danger,
            false => muted,
        };
        let count = match self.chosen.len() {
            0 if self.is_missing => "Choose at least one table".to_owned(),
            0 => "None chosen".to_owned(),
            count => format!("{} chosen", ui::count(count, "table", "tables")),
        };
        v_flex()
            .gap_2()
            .child(
                Input::new(&self.filter)
                    .small()
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).xsmall()),
            )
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
            .child(div().text_xs().text_color(color).child(count))
    }
}
