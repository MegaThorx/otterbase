use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, IndexPath, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        select::{SearchableVec, Select, SelectEvent, SelectState},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::{Catalog, ObjectName, Relation, VirtualKey};
use std::sync::Arc;
use uuid::Uuid;

use super::{Start, add, count_orphans, result};
use crate::{
    state::{State, links, notices},
    ui,
};

type Names = SelectState<SearchableVec<SharedString>>;

struct Form {
    connection: Uuid,
    catalog: Arc<Catalog>,
    /// The names in the lists below, in the same order.
    tables: Vec<ObjectName>,
    table: Entity<Names>,
    references: Entity<Names>,
    pairs: Vec<Pair>,
    check: Check,
    problem: Option<SharedString>,
    focus: FocusHandle,
    _changes: Vec<Subscription>,
}

/// A column, and the one it refers to.
struct Pair {
    column: Entity<Names>,
    referenced: Entity<Names>,
    _changes: [Subscription; 2],
}

enum Check {
    No,
    Running(#[allow(dead_code, reason = "dropping it stops the check")] Task<()>),
    Done(Result<u64, String>),
}

/// Lets the user make a virtual key.
pub fn ask(connection: Uuid, start: Start, window: &mut Window, cx: &mut App) {
    let Some(catalog) = State::global(cx).catalogs.read(cx).catalog(connection) else {
        let text = "The tables are only known while the connection is open.";
        return notices::info("Connect first", text, cx);
    };
    let form = cx.new(|cx| Form::new(connection, catalog, start, window, cx));
    let shown = form.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let entered = form.clone();
        dialog
            .title("New virtual key")
            .w(px(620.))
            .child(form.clone())
            .footer(ui::dialog_footer("Add"))
            .on_ok(move |_, _, cx| entered.update(cx, |form, cx| form.add(cx)))
    });
    shown.update(cx, |form, cx| form.focus_open(window, cx));
    ui::hold_focus(window, cx);
}

fn list(names: Vec<SharedString>, window: &mut Window, cx: &mut App) -> Entity<Names> {
    cx.new(|cx| SelectState::new(SearchableVec::new(names), None, window, cx).searchable(true))
}

/// Selects one of the names in a list.
fn pick(list: &Entity<Names>, ix: Option<usize>, window: &mut Window, cx: &mut App) {
    list.update(cx, |list, cx| {
        list.set_selected_index(ix.map(IndexPath::new), window, cx);
    });
}

fn columns(relation: Option<&Relation>) -> Vec<SharedString> {
    let columns = relation.into_iter().flat_map(|relation| &relation.columns);
    columns.map(|column| column.name.clone().into()).collect()
}

impl Form {
    fn new(
        connection: Uuid,
        catalog: Arc<Catalog>,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut tables = Vec::new();
        for schema in catalog.schemas.iter().filter(|schema| !schema.system) {
            for relation in &schema.relations {
                // Partitions only repeat the table they belong to.
                if relation.partition_of.is_none() {
                    tables.push(ObjectName::new(schema.name.clone(), relation.name.clone()));
                }
            }
        }
        let names: Vec<SharedString> = tables.iter().map(|t| t.to_string().into()).collect();
        let table = list(names.clone(), window, cx);
        let references = list(names, window, cx);
        let place = |name: &ObjectName| tables.iter().position(|table| table == name);
        pick(&table, place(&start.table), window, cx);
        pick(
            &references,
            start.references.as_ref().and_then(place),
            window,
            cx,
        );
        let changes = vec![
            cx.subscribe_in(&table, window, |this, _, _: &SelectEvent<_>, window, cx| {
                this.set_pairs(Vec::new(), window, cx);
            }),
            cx.subscribe_in(
                &references,
                window,
                |this, _, _: &SelectEvent<_>, window, cx| {
                    // The columns that are chosen already stay.
                    let chosen = this.pairs.iter().filter_map(|pair| value(&pair.column, cx));
                    let chosen = chosen.map(|column| (column, None)).collect();
                    this.set_pairs(chosen, window, cx);
                },
            ),
        ];
        let mut form = Self {
            connection,
            catalog,
            tables,
            table,
            references,
            pairs: Vec::new(),
            check: Check::No,
            problem: None,
            focus: cx.focus_handle(),
            _changes: changes,
        };
        let first = start.column.map(|column| (column, start.referenced_column));
        form.set_pairs(first.into_iter().collect(), window, cx);
        form
    }

    /// Focuses what is still to be chosen, or else the dialog, where Enter
    /// adds the key.
    fn focus_open(&self, window: &mut Window, cx: &mut Context<Self>) {
        let pairs = self.pairs.iter();
        let pairs = pairs.flat_map(|pair| [&pair.column, &pair.referenced]);
        let mut lists = [&self.table, &self.references].into_iter().chain(pairs);
        let open = lists.find(|list| list.read(cx).selected_value().is_none());
        match open.cloned() {
            Some(list) => list.update(cx, |list, cx| list.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
    }

    fn name(&self, list: &Entity<Names>, cx: &App) -> Option<ObjectName> {
        let name = list.read(cx).selected_value()?;
        let mut tables = self.tables.iter();
        tables
            .find(|table| table.to_string() == name.as_ref())
            .cloned()
    }

    fn relation(&self, list: &Entity<Names>, cx: &App) -> Option<&Relation> {
        self.catalog.relation(&self.name(list, cx)?)
    }

    /// Shows these columns, as many as the key of the other table has at
    /// least. What isn't given is guessed.
    fn set_pairs(
        &mut self,
        given: Vec<(String, Option<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key: Vec<String> = self
            .relation(&self.references, cx)
            .and_then(|relation| Some(relation.primary_key()?.columns.clone()))
            .unwrap_or_default();
        // A single column refers to whatever was pointed at.
        let count = match given.as_slice() {
            [(_, Some(_))] => 1,
            _ => key.len().max(given.len()).max(1),
        };
        self.pairs.clear();
        for ix in 0..count {
            let (column, referenced) = given.get(ix).cloned().unzip();
            let referenced = referenced.flatten().or_else(|| key.get(ix).cloned());
            // Keys of several columns mostly have the same names on both sides.
            let same = referenced.clone().filter(|name| {
                let own = self.relation(&self.table, cx);
                count > 1 && own.is_some_and(|own| own.column(name).is_some())
            });
            self.add_pair(column.or(same), referenced, window, cx);
        }
        self.changed(cx);
    }

    fn add_pair(
        &mut self,
        column: Option<String>,
        referenced: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut make = |table: &Entity<Names>, chosen: Option<String>, cx: &mut Context<Self>| {
            let names = columns(self.relation(table, cx));
            let ix = chosen.and_then(|name| names.iter().position(|n| n.as_ref() == name));
            let names = list(names, window, cx);
            pick(&names, ix, window, cx);
            let changes = cx.subscribe(&names, |this: &mut Self, _, _: &SelectEvent<_>, cx| {
                this.changed(cx);
            });
            (names, changes)
        };
        let (table, references) = (self.table.clone(), self.references.clone());
        let (column, first) = make(&table, column, cx);
        let (referenced, second) = make(&references, referenced, cx);
        self.pairs.push(Pair {
            column,
            referenced,
            _changes: [first, second],
        });
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.check = Check::No;
        self.problem = None;
        cx.notify();
    }

    fn key(&self, cx: &App) -> Option<VirtualKey> {
        let columns = |of: fn(&Pair) -> &Entity<Names>| -> Option<Vec<String>> {
            self.pairs.iter().map(|pair| value(of(pair), cx)).collect()
        };
        Some(VirtualKey {
            table: self.name(&self.table, cx)?,
            columns: columns(|pair| &pair.column)?,
            references: self.name(&self.references, cx)?,
            referenced_columns: columns(|pair| &pair.referenced)?,
        })
    }

    /// Why this can't be a key.
    fn mistake(&self, key: &VirtualKey, cx: &App) -> Option<&'static str> {
        let mut columns = key.columns.clone();
        columns.sort();
        columns.dedup();
        if columns.len() < key.columns.len() {
            return Some("Each column can only be used once.");
        }
        if key.table == key.references && key.columns == key.referenced_columns {
            return Some("A column can't refer to itself.");
        }
        let table = self.catalog.relation(&key.table)?;
        let is_real = table.foreign_keys.iter().any(|real| {
            real.references == key.references
                && real.columns == key.columns
                && real.referenced_columns == key.referenced_columns
        });
        if is_real {
            return Some("The database has this foreign key already.");
        }
        let is_known = links::keys(self.connection, cx).contains(key);
        is_known.then_some("There is a virtual key like this already.")
    }

    /// Something to know, though it doesn't forbid the key.
    fn doubt(&self, key: &VirtualKey) -> Option<String> {
        let (from, to) = (
            self.catalog.relation(&key.table)?,
            self.catalog.relation(&key.references)?,
        );
        let mut pairs = key.columns.iter().zip(&key.referenced_columns);
        pairs.find_map(|(a, b)| {
            let (a, b) = (from.column(a)?, to.column(b)?);
            (a.category != b.category).then(|| {
                format!(
                    "{} is {} and {} is {}, so comparing them can fail.",
                    a.name, a.type_name, b.name, b.type_name
                )
            })
        })
    }

    /// Closes the dialog if it returns true.
    fn add(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(key) = self.key(cx) else {
            self.problem = Some("Choose both tables and all columns.".into());
            cx.notify();
            return false;
        };
        if let Some(mistake) = self.mistake(&key, cx) {
            self.problem = Some(mistake.into());
            cx.notify();
            return false;
        }
        add(self.connection, vec![key], cx);
        true
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let connections = State::global(cx).connections.read(cx);
        let connection = connections.connection(self.connection).cloned();
        let (Some(key), Some(connection)) = (self.key(cx), connection) else {
            self.problem = Some("Choose both tables and all columns.".into());
            return cx.notify();
        };
        self.problem = None;
        self.check = Check::Running(cx.spawn(async move |this, cx| {
            let found = count_orphans(connection, key).await;
            let _ = this.update(cx, |this, cx| {
                this.check = Check::Done(found);
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn value(list: &Entity<Names>, cx: &App) -> Option<String> {
    list.read(cx).selected_value().map(|name| name.to_string())
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let arrow = || {
            div()
                .w(px(28.))
                .flex_shrink_0()
                .flex()
                .justify_center()
                .child(Icon::new(IconName::ArrowRight).small().text_color(muted))
        };
        let field = |list: &Entity<Names>, label: &'static str, hint: &'static str| {
            div().flex_1().min_w_0().child(
                Select::new(list)
                    .placeholder(hint)
                    .search_placeholder("Find")
                    .accessibility_label(label),
            )
        };
        let label = |text: &'static str| div().flex_1().text_sm().text_color(muted).child(text);
        let is_single = self.pairs.len() == 1;
        let pairs: Vec<_> = self
            .pairs
            .iter()
            .enumerate()
            .map(|(ix, pair)| {
                h_flex()
                    .child(field(&pair.column, "Column", "Column"))
                    .child(arrow())
                    .child(field(&pair.referenced, "Referenced column", "Column"))
                    .when(!is_single, |row| {
                        row.child(
                            Button::new(("remove", ix))
                                .icon(IconName::X)
                                .small()
                                .ghost()
                                .ml_1()
                                .tooltip("Remove this column")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pairs.remove(ix);
                                    this.changed(cx);
                                })),
                        )
                    })
            })
            .collect();
        let key = self.key(cx);
        let doubt = key.as_ref().and_then(|key| self.doubt(key));
        let is_running = matches!(self.check, Check::Running(_));
        let found = match &self.check {
            Check::No => None,
            Check::Running(_) => Some(Spinner::new().small().into_any_element()),
            Check::Done(found) => Some(
                div()
                    .min_w_0()
                    .text_sm()
                    .when(!matches!(found, Ok(0)), |this| this.text_color(danger))
                    .child(result(found))
                    .into_any_element(),
            ),
        };
        v_flex()
            .track_focus(&self.focus)
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child("Only Otterbase knows it. Nothing changes in the database."),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .child(label("Rows of"))
                            .child(div().w(px(28.)))
                            .child(label("refer to")),
                    )
                    .child(
                        h_flex()
                            .child(field(&self.table, "Table", "Table"))
                            .child(arrow())
                            .child(field(&self.references, "Referenced table", "Table")),
                    ),
            )
            .child(v_flex().gap_2().children(pairs))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("another")
                            .label("Another column")
                            .icon(IconName::Plus)
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_pair(None, None, window, cx);
                                this.changed(cx);
                            })),
                    )
                    .child(match is_running {
                        true => Button::new("stop")
                            .label("Stop")
                            .small()
                            .outline()
                            .on_click(cx.listener(|this, _, _, cx| this.changed(cx))),
                        false => Button::new("check")
                            .label("Check the rows")
                            .small()
                            .outline()
                            .tooltip("Counts rows that refer to nothing")
                            .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                    })
                    .children(found),
            )
            .children(doubt.map(|text| div().text_sm().text_color(muted).child(text)))
            .children(
                self.problem
                    .clone()
                    .map(|text| div().text_sm().text_color(danger).child(text)),
            )
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Fills in the form as somebody would who only knows the tables.
    pub fn guess(
        connection: Uuid,
        start: Start,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<VirtualKey> {
        let catalog = State::global(cx).catalogs.read(cx).catalog(connection)?;
        let form = cx.new(|cx| Form::new(connection, catalog, start, window, cx));
        let key = form.read(cx).key(cx)?;
        form.update(cx, |form, cx| form.add(cx)).then_some(key)
    }
}
