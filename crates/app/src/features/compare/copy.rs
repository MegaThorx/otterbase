//! The page that copies tables to another database, also of another kind.

use std::{collections::BTreeSet, sync::Arc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        resizable::{h_resizable, resizable_panel},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Connection,
    catalog::{Introspect, ObjectKind, ObjectName, RelationKind},
    compare::{Copy, CopyPlan, CopyTable, CopyTables, IfThere, OnMisfit, Other, PlannedTable},
    driver,
    transfer::{Control, Job, JobError, Running},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    dialogs::{Review, review},
    list::{ListPlace, TableList, table_list},
    load,
    rows::tables_of,
    side::{Chosen, Side, SideChanged, Takes, connection_name, short_names},
};
use crate::{
    features::{
        schedule,
        transfer::{parts, run},
    },
    registry::{Document, DocumentEvent, Saved},
    state::State,
    ui::{self, Choice},
};

const IF_THERE: [(IfThere, &str); 4] = [
    (IfThere::Fail, "Stop"),
    (IfThere::Append, "Add the rows to it"),
    (IfThere::Empty, "Empty it first"),
    (IfThere::Replace, "Replace it"),
];

const MISFITS: [(OnMisfit, &str); 2] = [
    (OnMisfit::Fail, "Copy nothing"),
    (OnMisfit::LeaveOut, "Leave the row out"),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    from: Chosen,
    to: Chosen,
    /// The tables that are ticked.
    on: BTreeSet<ObjectName>,
    /// Those with other names or types, or with less columns.
    changed: Vec<CopyTable>,
    if_there: IfThere,
    on_misfit: OnMisfit,
    indexes: bool,
    foreign_keys: bool,
    comments: bool,
    verify: bool,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            from: Chosen::default(),
            to: Chosen::default(),
            on: BTreeSet::new(),
            changed: Vec::new(),
            if_there: IfThere::default(),
            on_misfit: OnMisfit::default(),
            indexes: true,
            foreign_keys: true,
            comments: true,
            verify: true,
        }
    }
}

impl Kept {
    pub fn new(from: Chosen, to: Chosen, on: Vec<ObjectName>) -> Self {
        Self {
            from,
            to,
            on: on.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn saved(&self) -> Saved {
        Saved {
            connection: self.to.connection.or(self.from.connection),
            state: serde_json::to_value(self).unwrap_or_default(),
            text: String::new(),
        }
    }
}

/// A column of the selected table.
struct Line {
    column: String,
    from_type: SharedString,
    to_type: Entity<InputState>,
}

/// What was worked out for the ticked tables.
struct Planned {
    plan: Arc<CopyPlan>,
    from: Connection,
    sql: String,
}

pub struct CopyPage {
    from: Entity<Side>,
    to: Entity<Side>,
    tables: Vec<ObjectName>,
    kept: Kept,
    if_there: Choice<IfThere>,
    on_misfit: Choice<OnMisfit>,
    selected: Option<ObjectName>,
    /// Of the selected table.
    name: Entity<InputState>,
    lines: Vec<Line>,
    lines_of: Option<ObjectName>,
    planned: Option<Planned>,
    planning: Option<Task<()>>,
    /// Why there is no plan.
    trouble: Option<SharedString>,
    /// Whether the tables have just been copied, so that it's no wonder when
    /// they are there already.
    is_copied: bool,
    list: ListPlace,
    focus: FocusHandle,
    _changes: Vec<Subscription>,
}

impl EventEmitter<DocumentEvent> for CopyPage {}

impl Document for CopyPage {
    const KIND: &'static str = "compare.copy";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kept: Kept = serde_json::from_value(saved.state).unwrap_or_default();
        let (from, to) = (kept.from.clone(), kept.to.clone());
        let from = cx.new(|cx| Side::new("Copy from", Takes::Schema, from, window, cx));
        let to = cx.new(|cx| Side::new("to", Takes::Schema, to, window, cx));
        let if_there = Choice::new(IF_THERE.map(|(v, t)| (v, t.into())), window, cx);
        if_there.select(kept.if_there, window, cx);
        let on_misfit = Choice::new(MISFITS.map(|(v, t)| (v, t.into())), window, cx);
        on_misfit.select(kept.on_misfit, window, cx);
        let name = cx.new(|cx| InputState::new(window, cx));
        let catalogs = State::global(cx).catalogs.clone();
        let changes = vec![
            cx.subscribe_in(&from, window, |this, _, _: &SideChanged, window, cx| {
                let from = this.from.read(cx).chosen(cx);
                if (&from.connection, &from.schema)
                    != (&this.kept.from.connection, &this.kept.from.schema)
                {
                    this.tables.clear();
                    this.kept.on.clear();
                    this.kept.changed.clear();
                    this.lines_of = None;
                }
                this.kept.from = from;
                this.follow(window, cx);
                this.changed(cx);
            }),
            cx.subscribe_in(&to, window, |this, _, _: &SideChanged, _, cx| {
                this.kept.to = this.to.read(cx).chosen(cx);
                this.changed(cx);
            }),
            cx.subscribe_in(&catalogs, window, |this, _, _, window, cx| {
                this.follow(window, cx);
            }),
            cx.observe(if_there.state(), |this, _, cx| this.choices(cx)),
            cx.observe(on_misfit.state(), |this, _, cx| this.choices(cx)),
            cx.subscribe(&name, |this, name, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let name = name.read(cx).value().trim().to_owned();
                    this.change(cx, move |table| {
                        table.to.name = match name.is_empty() {
                            true => table.from.name.clone(),
                            false => name,
                        };
                    });
                }
            }),
        ];
        let mut this = Self {
            from,
            to,
            tables: Vec::new(),
            kept,
            if_there,
            on_misfit,
            selected: None,
            name,
            lines: Vec::new(),
            lines_of: None,
            planned: None,
            planning: None,
            trouble: None,
            is_copied: false,
            list: ListPlace::new(cx),
            focus: cx.focus_handle(),
            _changes: changes,
        };
        this.follow(window, cx);
        this
    }

    fn save(&self, cx: &App) -> Saved {
        let mut kept = self.kept.clone();
        kept.from = self.from.read(cx).chosen(cx);
        kept.to = self.to.read(cx).chosen(cx);
        kept.saved()
    }

    fn title(&self, cx: &App) -> SharedString {
        match short_names([&self.from, &self.to], cx) {
            Some([from, to]) => format!("Copy {from} → {to}").into(),
            None => "Copy tables".into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::Copy
    }

    fn connection(&self) -> Option<Uuid> {
        // It is the one that changes.
        self.kept.to.connection.or(self.kept.from.connection)
    }
}

/// Whether tables can have comments there, as far as it is known.
fn has_comments(side: &Entity<Side>, cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    let profile = side
        .read(cx)
        .connection(cx)
        .and_then(|id| connections.profile(id));
    let driver = profile.and_then(|profile| driver::by_id(&profile.params.driver));
    driver
        .and_then(|driver| driver.dialect().ddl())
        .is_none_or(|ddl| ddl.has_comment(ObjectKind::Relation(RelationKind::Table)))
}

impl CopyPage {
    /// Lists the tables of the schema, once they are known.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tables = tables_of(&self.from.clone(), cx);
        if tables.is_empty() || (tables == self.tables && self.lines_of.is_some()) {
            return cx.notify();
        }
        self.tables = tables;
        let there = &self.tables;
        self.kept.on.retain(|table| there.contains(table));
        let is_there = |table: &&ObjectName| there.contains(table);
        if self.selected.as_ref().filter(is_there).is_none() {
            let first = there.iter().find(|table| self.kept.on.contains(table));
            self.selected = first.or(there.first()).cloned();
        }
        self.show_lines(window, cx);
        self.plan(cx);
        cx.notify();
    }

    fn choices(&mut self, cx: &mut Context<Self>) {
        let if_there = self.if_there.value(cx).unwrap_or_default();
        let on_misfit = self.on_misfit.value(cx).unwrap_or_default();
        if (if_there, on_misfit) != (self.kept.if_there, self.kept.on_misfit) {
            (self.kept.if_there, self.kept.on_misfit) = (if_there, on_misfit);
            self.changed(cx);
        }
    }

    /// Something was chosen, so there will be another plan.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.plan(cx);
        cx.emit(DocumentEvent::Changed);
        cx.notify();
    }

    /// What the user has said about a table, or what is usual.
    fn table(&self, from: &ObjectName) -> CopyTable {
        let mut changed = self.kept.changed.iter();
        let mut table = changed
            .find(|table| table.from == *from)
            .cloned()
            .unwrap_or_else(|| CopyTable::new(from.clone(), from.clone()));
        table.to.schema = self.kept.to.schema.clone().unwrap_or_default();
        table
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut CopyTable)) {
        let Some(from) = self.selected.clone() else {
            return;
        };
        let mut table = self.table(&from);
        change(&mut table);
        self.kept.changed.retain(|other| other.from != from);
        let is_usual =
            table.to.name == from.name && table.types.is_empty() && table.without.is_empty();
        if !is_usual {
            self.kept.changed.push(table);
        }
        self.changed(cx);
    }

    fn job(&self) -> CopyTables {
        let on = self.tables.iter();
        let on = on.filter(|table| self.kept.on.contains(table));
        CopyTables {
            tables: on.map(|table| self.table(table)).collect(),
            if_there: self.kept.if_there,
            on_misfit: self.kept.on_misfit,
            indexes: self.kept.indexes,
            foreign_keys: self.kept.foreign_keys,
            comments: self.kept.comments,
            verify: self.kept.verify,
        }
    }

    fn of_plan(&self, from: &ObjectName) -> Option<&PlannedTable> {
        let tables = &self.planned.as_ref()?.plan.tables;
        tables.iter().find(|table| table.from == *from)
    }

    /// Shows the columns of the selected table.
    fn show_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.selected.clone() else {
            return;
        };
        let catalog = self.from.read(cx).catalog(cx);
        let relation = catalog
            .as_ref()
            .and_then(|catalog| catalog.relation(&table));
        let Some(relation) = relation else { return };
        self.lines_of = Some(table.clone());
        let chosen = self.table(&table);
        parts::set(&self.name, chosen.to.name.clone(), window, cx);
        let lines = relation.columns.iter().map(|column| {
            let own = chosen.types.iter().find(|(name, _)| *name == column.name);
            let own = own.map_or(String::new(), |(_, own)| own.clone());
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Automatic")
                    .default_value(own)
            });
            let name = column.name.clone();
            cx.subscribe(&input, move |this: &mut Self, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().trim().to_owned();
                    let name = name.clone();
                    this.change(cx, move |table| {
                        table.types.retain(|(column, _)| *column != name);
                        if !text.is_empty() {
                            table.types.push((name, text));
                        }
                    });
                }
            })
            .detach();
            Line {
                column: column.name.clone(),
                from_type: column.type_name.clone().into(),
                to_type: input,
            }
        });
        self.lines = lines.collect();
        self.fill(window, cx);
        cx.notify();
    }

    /// Puts the proposed types into the fields that the user left alone.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(table) = self.lines_of.clone() else {
            return;
        };
        let chosen = self.table(&table);
        let Some(planned) = self.of_plan(&table) else {
            return;
        };
        let mut found = Vec::new();
        for line in &self.lines {
            let is_own = chosen.types.iter().any(|(name, _)| *name == line.column);
            let is_typing = line.to_type.focus_handle(cx).is_focused(window);
            let mut columns = planned.columns.iter();
            let column = columns.find(|column| column.from == line.column);
            if let Some(column) = column.filter(|_| !is_own && !is_typing) {
                found.push((line.to_type.clone(), column.to_type.clone()));
            }
        }
        for (input, text) in found {
            if input.read(cx).value() != text {
                parts::set(&input, text, window, cx);
            }
        }
    }

    /// Works out what the ticked tables will be like.
    fn plan(&mut self, cx: &mut Context<Self>) {
        self.planned = None;
        self.trouble = None;
        self.is_copied = false;
        self.planning = None;
        let (from, to) = (
            self.from.read(cx).connection(cx),
            self.to.read(cx).connection(cx),
        );
        let job = self.job();
        let (Some(from), Some(to)) = (from, to) else {
            return;
        };
        if job.tables.is_empty() || self.kept.to.schema.is_none() {
            return;
        }
        self.planning = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(parts::PAUSE).await;
            let result = async {
                let from = load::open(from, cx).await?;
                let to = load::open(to, cx).await?;
                let work = Running::start(move |control: &Control| {
                    let plan = job.plan(&from, &to, control)?;
                    let sql = plan.statements(to.dialect()).join(";\n");
                    let plan = Arc::new(plan);
                    Ok(Planned { plan, from, sql })
                });
                work.result().await
            }
            .await;
            let _ = this.update(cx, |this, cx| this.show_plan(result, cx));
        }));
    }

    fn show_plan(&mut self, result: Result<Planned, JobError>, cx: &mut Context<Self>) {
        self.planning = None;
        match result {
            Ok(planned) => self.planned = Some(planned),
            Err(error) => self.trouble = Some(error.message.into()),
        }
        cx.notify();
        let this = cx.weak_entity();
        if let Some(window) = crate::shell::window(cx) {
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| this.fill(window, cx))
                });
            });
        }
    }

    /// Shows what will happen, and starts it after a yes.
    pub fn copy(&mut self, cx: &mut Context<Self>) {
        let (Some(planned), Some(id)) = (&self.planned, self.to.read(cx).connection(cx)) else {
            return;
        };
        let (plan, from, sql) = (
            planned.plan.clone(),
            planned.from.clone(),
            planned.sql.clone(),
        );
        let place = self.to.read(cx).name(cx);
        let title = format!(
            "Copy {} to {place}",
            ui::count(plan.tables.len(), "table", "tables")
        );
        let question = Review {
            title: format!("{title}?").into(),
            ok: "Copy",
            is_serious: plan.tables.iter().any(|t| t.drops_table || t.empties_table),
            connection: id,
            lines: self.lines_to_know(&plan),
            sql: sql.clone(),
        };
        let page = cx.weak_entity();
        let schema = self.kept.to.schema.clone().unwrap_or_default();
        let agreed = move |seen: bool, cx: &mut App| {
            let (plan, from) = (plan.clone(), from.clone());
            let (page, schema) = (page.clone(), schema.clone());
            run::run_prepared(
                title.clone(),
                id,
                (sql.clone(), seen),
                move |to| {
                    Running::start(move |control| Ok(plan.run(&from, &to, control)?.report(&plan)))
                },
                move |is_done, cx| {
                    let catalogs = State::global(cx).catalogs.clone();
                    catalogs.update(cx, |catalogs, cx| {
                        catalogs.read(id, Introspect::schema(schema), cx);
                    });
                    let _ = page.update(cx, |this, cx| {
                        this.plan(cx);
                        this.is_copied = is_done;
                        cx.notify();
                    });
                },
                cx,
            );
        };
        review(question, agreed, cx);
    }

    fn lines_to_know(&self, plan: &CopyPlan) -> Vec<(bool, SharedString)> {
        let mut lines = Vec::new();
        let names = |tables: Vec<&PlannedTable>| {
            let names: Vec<_> = tables.iter().map(|table| table.to.name.as_str()).collect();
            names.join(", ")
        };
        let dropped: Vec<_> = plan.tables.iter().filter(|t| t.drops_table).collect();
        let emptied: Vec<_> = plan.tables.iter().filter(|t| t.empties_table).collect();
        if !dropped.is_empty() {
            let text = format!("Dropped with all rows and made anew: {}.", names(dropped));
            lines.push((true, text.into()));
        }
        if !emptied.is_empty() {
            let text = format!("All rows are deleted first: {}.", names(emptied));
            lines.push((true, text.into()));
        }
        let notes: usize = plan.tables.iter().map(|table| table.notes.len()).sum();
        if notes > 0 {
            let text = format!(
                "{} about what isn't carried over or changes, listed at each table.",
                ui::count(notes, "note", "notes")
            );
            lines.push((false, text.into()));
        }
        lines.push((
            false,
            match self.kept.on_misfit {
                OnMisfit::Fail => {
                    "If a value doesn't fit its new type, nothing is copied and nothing changes."
                }
                OnMisfit::LeaveOut => {
                    "Rows with a value that doesn't fit its new type are left out and reported."
                }
            }
            .into(),
        ));
        lines
    }

    fn schedule(&self, cx: &mut App) {
        let (from, to) = (
            self.from.read(cx).connection(cx),
            self.to.read(cx).connection(cx),
        );
        if let (Some(from), Some(to)) = (from, to) {
            let other = Other::new(from, connection_name(from, cx));
            schedule::add(to, Job::Copy(Copy::new(other, self.job())), cx);
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        v_flex()
            .flex_shrink_0()
            .p_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.from.clone())
            .child(self.to.clone())
    }

    fn options(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        type Field = fn(&mut Kept) -> &mut bool;
        let boxes: [(&'static str, &'static str, bool, Field); 4] = [
            ("indexes", "Indexes", self.kept.indexes, |k| &mut k.indexes),
            (
                "foreign-keys",
                "Foreign keys",
                self.kept.foreign_keys,
                |k| &mut k.foreign_keys,
            ),
            ("comments", "Comments", self.kept.comments, |k| {
                &mut k.comments
            }),
            (
                "verify",
                "Compare all rows afterwards",
                self.kept.verify,
                |k| &mut k.verify,
            ),
        ];
        let has_comments = [&self.from, &self.to]
            .into_iter()
            .all(|side| has_comments(side, cx));
        let boxes = boxes
            .into_iter()
            .filter(|(id, ..)| *id != "comments" || has_comments);
        let boxes = boxes.map(|(id, label, is_on, field)| {
            Checkbox::new(id)
                .accessibility_label(label)
                .label(label)
                .checked(is_on)
                .on_click(cx.listener(move |this, on, _, cx| {
                    *field(&mut this.kept) = *on;
                    this.changed(cx);
                }))
        });
        let boxes: Vec<_> = boxes.collect();
        let choice = |label: &'static str, field: AnyElement| {
            h_flex()
                .gap_2()
                .text_sm()
                .child(label)
                .child(div().w(px(180.)).child(field))
        };
        h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .px_3()
            .py_2()
            .gap_x_5()
            .gap_y_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(choice(
                "If a table is there",
                self.if_there
                    .field("If a table is there")
                    .small()
                    .into_any_element(),
            ))
            .child(choice(
                "If a value doesn't fit",
                self.on_misfit
                    .field("If a value doesn't fit")
                    .small()
                    .into_any_element(),
            ))
            .children(boxes)
    }

    fn details(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let Some(table) = self.selected.clone().filter(|_| !self.lines.is_empty()) else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .text_center()
                .text_color(muted)
                .child(div().max_w(px(480.)).child(
                    "Copies tables with their rows, keys, and indexes to another schema or \
                     another database, also of another kind.",
                ))
                .into_any_element();
        };
        let is_on = self.kept.on.contains(&table);
        let chosen = self.table(&table);
        let planned = self.of_plan(&table);
        let keeps_table = planned.is_some_and(|planned| planned.keeps_table);
        let (first, second, third) = (px(230.), px(190.), px(260.));
        let head = h_flex()
            .flex_shrink_0()
            .px_3()
            .py_1()
            .gap_3()
            .text_xs()
            .text_color(muted)
            .border_b_1()
            .border_color(border)
            .child(div().w(first).child("Column"))
            .child(div().w(second).child("Type here"))
            .child(div().w(third).child("Type there"));
        let lines = self.lines.iter().enumerate().map(|(ix, line)| {
            let is_copied = !chosen.without.contains(&line.column);
            let column = planned.and_then(|planned| {
                let mut columns = planned.columns.iter();
                columns.find(|column| column.from == line.column)
            });
            let warning = match column {
                Some(column) if !column.is_copied => Some("The database there computes it."),
                Some(column) if column.is_narrower => Some("Not every value fits."),
                _ => None,
            };
            let name = line.column.clone();
            h_flex()
                .h(px(34.))
                .px_3()
                .gap_3()
                .text_sm()
                .child(
                    h_flex()
                        .w(first)
                        .flex_shrink_0()
                        .gap_2()
                        .child(
                            Checkbox::new(("column", ix))
                                .accessibility_label(format!("Copy {name}"))
                                .checked(is_copied)
                                .on_click(cx.listener(move |this, on: &bool, _, cx| {
                                    let (name, on) = (name.clone(), *on);
                                    this.change(cx, move |table| {
                                        table.without.retain(|other| *other != name);
                                        if !on {
                                            table.without.push(name);
                                        }
                                    });
                                })),
                        )
                        .child(div().min_w_0().truncate().child(line.column.clone())),
                )
                .child(
                    div()
                        .w(second)
                        .flex_shrink_0()
                        .truncate()
                        .text_color(muted)
                        .child(line.from_type.clone()),
                )
                .child(
                    div().w(third).flex_shrink_0().child(
                        Input::new(&line.to_type)
                            .small()
                            .disabled(!is_copied || keeps_table)
                            .aria_label(format!("Type of {} there", line.column)),
                    ),
                )
                .children(warning.map(|warning| {
                    h_flex()
                        .min_w_0()
                        .gap_1p5()
                        .text_xs()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .text_color(theme.warning),
                        )
                        .child(div().min_w_0().truncate().child(warning))
                }))
        });
        let lines: Vec<_> = lines.collect();
        let notes = planned.map(|planned| planned.notes.clone());
        let notes = notes.unwrap_or_default().into_iter().map(|note| {
            h_flex()
                .gap_2()
                .items_start()
                .child(
                    Icon::new(IconName::Info)
                        .xsmall()
                        .mt_1()
                        .text_color(theme.info),
                )
                .child(div().flex_1().min_w_0().child(note))
        });
        let notes: Vec<_> = notes.collect();
        let what = planned.map(|planned| match () {
            () if planned.drops_table => "It is there already, and will be dropped and made anew.",
            () if planned.empties_table => "It is there already, and loses all of its rows first.",
            () if planned.keeps_table => "It is there already, and gets these rows as well.",
            () => "It will be created.",
        });
        let what = match is_on {
            true => what.unwrap_or(""),
            false => "It isn't ticked, so it won't be copied.",
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .text_sm()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(format!("{} becomes", table.name)),
                    )
                    .child(
                        div()
                            .w(px(220.))
                            .flex_shrink_0()
                            .child(Input::new(&self.name).small().aria_label("Name there")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(muted)
                            .child(what),
                    ),
            )
            .child(head)
            .child(
                div()
                    .id("columns")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .py_1()
                    .children(lines),
            )
            .when(!notes.is_empty(), |page| {
                page.child(
                    v_flex()
                        .id("notes")
                        .flex_shrink_0()
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .gap_1()
                        .text_sm()
                        .border_t_1()
                        .border_color(border)
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("What will be different"),
                        )
                        .children(notes),
                )
            })
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_ready = self.planned.is_some();
        h_flex()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(self.planning.is_some().then(|| Spinner::new().small()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Views, triggers, and routines aren't copied: each kind of database \
                         writes them in its own way.",
                    ),
            )
            .child(
                Button::new("schedule")
                    .label("Schedule…")
                    .small()
                    .outline()
                    .disabled(!is_ready)
                    .on_click(cx.listener(|this, _, _, cx| this.schedule(cx))),
            )
            .child(
                Button::new("copy")
                    .label("Copy…")
                    .small()
                    .primary()
                    .disabled(!is_ready)
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            )
    }
}

impl TableList for CopyPage {
    const VERB: &'static str = "Copy";

    fn place(&self) -> &ListPlace {
        &self.list
    }

    fn count(&self) -> usize {
        self.tables.len()
    }

    fn label(&self, ix: usize) -> String {
        self.tables[ix].name.clone()
    }

    fn is_on(&self, ix: usize) -> bool {
        self.kept.on.contains(&self.tables[ix])
    }

    fn selected_ix(&self) -> Option<usize> {
        let selected = self.selected.as_ref();
        self.tables.iter().position(|table| Some(table) == selected)
    }

    fn news(&self, ix: usize, cx: &App) -> AnyElement {
        let planned = self.of_plan(&self.tables[ix]);
        let notes = planned.map_or(0, |planned| planned.notes.len());
        let rows = planned.and_then(|planned| planned.estimated_rows);
        h_flex()
            .flex_shrink_0()
            .gap_2()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .children(rows.map(|rows| format!("~{}", ui::count(rows as usize, "row", "rows"))))
            .when(notes > 0, |news| {
                news.child(
                    h_flex()
                        .gap_0p5()
                        .child(
                            Icon::new(IconName::Info)
                                .xsmall()
                                .text_color(cx.theme().info),
                        )
                        .child(ui::grouped(notes)),
                )
            })
            .into_any_element()
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let table = self.tables[ix].clone();
        if self.selected.as_ref() == Some(&table) {
            return;
        }
        self.selected = Some(table);
        cx.notify();
        let this = cx.weak_entity();
        if let Some(window) = crate::shell::window(cx) {
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| this.show_lines(window, cx))
                });
            });
        }
    }

    fn tick(&mut self, ix: usize, cx: &mut Context<Self>) {
        let table = self.tables[ix].clone();
        if !self.kept.on.remove(&table) {
            self.kept.on.insert(table);
        }
        self.changed(cx);
    }
}

impl Focusable for CopyPage {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        match self.tables.is_empty() {
            true => self.focus.clone(),
            false => self.list.focus.clone(),
        }
    }
}

impl Render for CopyPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let are_all_on = self.tables.len() == self.kept.on.len();
        let tables = v_flex()
            .size_full()
            .child(table_list(
                self,
                "The tables appear here once the first side is connected.",
                cx,
            ))
            .child(
                h_flex()
                    .flex_shrink_0()
                    .p_1()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        Button::new("all")
                            .label(if are_all_on { "Tick none" } else { "Tick all" })
                            .small()
                            .ghost()
                            .disabled(self.tables.is_empty())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.kept.on = match are_all_on {
                                    true => BTreeSet::new(),
                                    false => this.tables.iter().cloned().collect(),
                                };
                                this.changed(cx);
                            })),
                    ),
            );
        v_flex()
            .size_full()
            .key_context("Compare")
            .track_focus(&self.focus)
            .child(self.header(cx))
            .child(self.options(cx))
            .children(
                self.trouble
                    .clone()
                    .map(|e| ui::banner(e, !self.is_copied, cx)),
            )
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("copy-panels")
                        .child(resizable_panel().size(px(320.)).child(tables))
                        .child(resizable_panel().child(self.details(cx))),
                ),
            )
            .child(self.footer(cx))
    }
}

#[cfg(test)]
impl CopyPage {
    pub fn is_planned(&self) -> bool {
        self.planned.is_some()
    }

    pub fn trouble(&self) -> Option<SharedString> {
        self.trouble.clone()
    }

    pub fn if_there(&mut self, what: IfThere, cx: &mut Context<Self>) {
        self.kept.if_there = what;
        self.changed(cx);
    }
}
