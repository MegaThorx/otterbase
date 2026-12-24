//! The dialog that says which tables and columns belong together, and which
//! columns find a row.

use std::sync::Arc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _, checkbox::Checkbox, h_flex, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::{Catalog, ObjectName, Relation},
    compare::TablePair,
};

use crate::{
    features::transfer::parts,
    ui::{self, Choice},
};

struct Line {
    column: String,
    type_name: SharedString,
    /// The column of the other table. `None` leaves this one out.
    other: Choice<Option<String>>,
    is_key: bool,
}

pub struct PairForm {
    catalogs: (Arc<Catalog>, Arc<Catalog>),
    /// Can be chosen only for a new pair.
    now: Choice<ObjectName>,
    is_new: bool,
    wanted: Choice<ObjectName>,
    /// For which tables the lines are.
    shown: Option<(ObjectName, ObjectName)>,
    lines: Vec<Line>,
    pair: Option<TablePair>,
    error: Option<SharedString>,
    _changes: Vec<Subscription>,
}

fn options(tables: &[ObjectName]) -> Vec<(ObjectName, SharedString)> {
    let names = tables.iter();
    names
        .map(|table| (table.clone(), table.name.clone().into()))
        .collect()
}

/// Asks for a pair. `pair` is the one to change; without one, the tables can
/// be chosen, too.
pub fn show(
    pair: Option<TablePair>,
    catalogs: (Arc<Catalog>, Arc<Catalog>),
    tables: (Vec<ObjectName>, Vec<ObjectName>),
    done: impl Fn(TablePair, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let is_new = pair.is_none();
    let form = cx.new(|cx| {
        let now = Choice::new(options(&tables.0), window, cx);
        let wanted = Choice::new(options(&tables.1), window, cx);
        if let Some(pair) = &pair {
            now.select(pair.now.clone(), window, cx);
            wanted.select(pair.wanted.clone(), window, cx);
        }
        let changes = [now.state().clone(), wanted.state().clone()].map(|state| {
            cx.observe_in(&state, window, |this: &mut PairForm, _, window, cx| {
                this.follow(window, cx);
            })
        });
        let mut form = PairForm {
            catalogs,
            now,
            is_new,
            wanted,
            shown: None,
            lines: Vec::new(),
            pair,
            error: None,
            _changes: changes.into(),
        };
        form.follow(window, cx);
        form
    });
    let done = std::rc::Rc::new(done);
    window.open_dialog(cx, move |dialog, _, _| {
        let (submitted, done) = (form.clone(), done.clone());
        dialog
            .title(match is_new {
                true => "Pair two tables",
                false => "Table and columns",
            })
            .w(px(680.))
            .overlay_closable(false)
            .child(form.clone())
            .footer(ui::dialog_footer("Use"))
            .on_ok(move |_, _, cx| {
                let pair = submitted.update(cx, PairForm::submit);
                let is_fine = pair.is_some();
                if let Some(pair) = pair {
                    let done = done.clone();
                    cx.defer(move |cx| done(pair, cx));
                }
                is_fine
            })
    });
    ui::hold_focus(window, cx);
}

fn usual_key(table: &Relation) -> Vec<String> {
    let key = table.primary_key();
    key.map_or(Vec::new(), |key| key.columns.clone())
}

impl PairForm {
    fn tables(&self) -> Option<(&Relation, &Relation)> {
        let (now, wanted) = self.shown.as_ref()?;
        let (mine, theirs) = &self.catalogs;
        Some((mine.relation(now)?, theirs.relation(wanted)?))
    }

    /// Lists the columns of the tables that are chosen.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(now), Some(wanted)) = (self.now.value(cx), self.wanted.value(cx)) else {
            return;
        };
        let shown = Some((now.clone(), wanted.clone()));
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        self.error = None;
        let pair = self.pair.as_ref();
        let pair = pair.filter(|pair| pair.now == now && pair.wanted == wanted);
        let Some((mine, theirs)) = self.tables() else {
            self.lines.clear();
            return cx.notify();
        };
        let key = match pair {
            Some(pair) if !pair.key.is_empty() => pair.key.clone(),
            _ => usual_key(mine),
        };
        let partner = |name: &str| -> Option<String> {
            if let Some(pair) = pair {
                if pair.without.iter().any(|other| other == name) {
                    return None;
                }
                if !pair.columns.is_empty() {
                    let mut columns = pair.columns.iter();
                    return columns.find(|(a, _)| a == name).map(|(_, b)| b.clone());
                }
            }
            let is_same = |other: &&str| other.eq_ignore_ascii_case(name);
            let names = theirs.columns.iter().map(|column| &*column.name);
            theirs
                .column(name)
                .map(|column| &*column.name)
                .or_else(|| names.clone().find(is_same))
                .map(str::to_owned)
        };
        let columns: Vec<_> = mine
            .columns
            .iter()
            .map(|column| {
                let is_key = key.contains(&column.name);
                let type_name = SharedString::from(column.type_name.clone());
                (
                    column.name.clone(),
                    type_name,
                    partner(&column.name),
                    is_key,
                )
            })
            .collect();
        let others: Vec<_> = std::iter::once((None, SharedString::from("Not compared")))
            .chain(theirs.columns.iter().map(|column| {
                let title = format!("{}  {}", column.name, column.type_name);
                (Some(column.name.clone()), title.into())
            }))
            .collect();
        let lines = columns
            .into_iter()
            .map(|(column, type_name, other, is_key)| {
                let choice = Choice::new(others.clone(), window, cx);
                choice.select(other, window, cx);
                Line {
                    column,
                    type_name,
                    other: choice,
                    is_key,
                }
            });
        self.lines = lines.collect();
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> Option<TablePair> {
        cx.notify();
        let (now, wanted) = self.shown.clone()?;
        let (mine, _) = self.tables()?;
        let usual = usual_key(mine);
        let mut pair = TablePair::new(now, wanted);
        let mut has_other_names = false;
        for line in &self.lines {
            match line.other.value(cx).flatten() {
                Some(other) => {
                    has_other_names |= other != line.column;
                    if let Some((mine, _)) = pair.columns.iter().find(|(_, taken)| *taken == other)
                    {
                        let text = format!("{mine} and {} can't both be {other}.", line.column);
                        self.error = Some(text.into());
                        return None;
                    }
                    pair.columns.push((line.column.clone(), other));
                }
                None if line.is_key => {
                    let text = format!(
                        "{} is part of the key, so it has to be compared.",
                        line.column
                    );
                    self.error = Some(text.into());
                    return None;
                }
                None => pair.without.push(line.column.clone()),
            }
        }
        let key = self.lines.iter().filter(|line| line.is_key);
        pair.key = key.map(|line| line.column.clone()).collect();
        if pair.key.is_empty() {
            self.error = Some("Tick the columns of the key.".into());
            return None;
        }
        let is_usual = usual.len() == pair.key.len() && usual.iter().all(|c| pair.key.contains(c));
        if is_usual {
            pair.key.clear();
        }
        // The usual names go along if a column is added later.
        if !has_other_names {
            pair.columns.clear();
        }
        Some(pair)
    }
}

impl Render for PairForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let name = |table: Option<ObjectName>| {
            let name = table.map_or(String::new(), |table| table.name);
            div().text_sm().child(name).into_any_element()
        };
        let head = h_flex()
            .px_2()
            .py_1()
            .gap_3()
            .text_xs()
            .text_color(muted)
            .border_b_1()
            .border_color(border)
            .child(div().w(px(56.)).child("Key"))
            .child(div().flex_1().child("Column"))
            .child(div().w(px(260.)).child("Compared with"));
        let lines = self.lines.iter().enumerate().map(|(ix, line)| {
            h_flex()
                .h(px(34.))
                .px_2()
                .gap_3()
                .text_sm()
                .child(
                    div().w(px(56.)).flex_shrink_0().child(
                        Checkbox::new(("key", ix))
                            .accessibility_label(format!("{} is part of the key", line.column))
                            .checked(line.is_key)
                            .on_click(cx.listener(move |this, on, _, cx| {
                                this.lines[ix].is_key = *on;
                                this.error = None;
                                cx.notify();
                            })),
                    ),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_2()
                        .child(div().flex_shrink_0().child(line.column.clone()))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(line.type_name.clone()),
                        ),
                )
                .child(
                    div()
                        .w(px(260.))
                        .flex_shrink_0()
                        .child(line.other.field("Compared with").small()),
                )
        });
        let lines: Vec<_> = lines.collect();
        v_flex()
            .gap_3()
            .child(parts::row(
                "Change",
                match self.is_new {
                    true => self.now.field("Change").small().into_any_element(),
                    false => name(self.now.value(cx)),
                },
            ))
            .child(parts::row(
                "to be like",
                self.wanted.field("to be like").small(),
            ))
            .child(
                v_flex()
                    .border_1()
                    .border_color(border)
                    .rounded(theme.radius)
                    .child(head)
                    .child(
                        div()
                            .id("columns")
                            .max_h(px(360.))
                            .overflow_y_scroll()
                            .children(lines),
                    ),
            )
            .child(parts::note(
                "Two rows belong together if they have the same key.",
                cx,
            ))
            .child(parts::problem(self.error.clone(), cx))
    }
}
