use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, checkbox::Checkbox, h_flex,
        scroll::ScrollableElement as _, spinner::Spinner, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::{Catalog, Proposal, VirtualKey, propose_keys};
use uuid::Uuid;

use super::{Start, add, ask, count_orphans, remove, result, side};
use crate::{
    registry::{Document, DocumentEvent, Saved},
    state::{
        State,
        catalogs::CatalogEvent,
        links::{self, LinksEvent},
    },
    ui::{self, ActiveLook as _, Letters as _, menus::Entry, size},
};

/// How tall a line is.
const LINE: f32 = 44.;
/// How wide the end of a line is, with what can be done with a key.
const ENDS: f32 = 420.;

/// So many checks run at once, not to keep the server busy.
const AT_ONCE: usize = 2;

/// The virtual keys of a database, and proposals for more.
pub struct VirtualKeys {
    pub connection: Option<Uuid>,
    seen: Option<(Arc<Catalog>, Arc<Vec<VirtualKey>>)>,
    proposals: Vec<Proposal>,
    looking: Option<Task<()>>,
    rows: Vec<Row>,
    chosen: HashSet<VirtualKey>,
    checks: HashMap<VirtualKey, Check>,
    /// Still to be checked.
    queue: Vec<VirtualKey>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _changes: [Subscription; 3],
}

enum Check {
    Running(#[allow(dead_code, reason = "dropping it stops the check")] Task<()>),
    Done(Result<u64, String>),
}

enum Row {
    /// The names of the columns above the keys.
    Names,
    Title(SharedString),
    Hint(&'static str),
    /// Whether what it needs is still there.
    Key(VirtualKey, bool),
    Proposal(Proposal),
}

impl EventEmitter<DocumentEvent> for VirtualKeys {}

impl Document for VirtualKeys {
    const KIND: &'static str = "virtual-keys";

    fn open(saved: Saved, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = State::global(cx);
        let (catalogs, all, connections) = (
            state.catalogs.clone(),
            state.links.clone(),
            state.connections.clone(),
        );
        let mut this = Self {
            connection: saved.connection,
            seen: None,
            proposals: Vec::new(),
            looking: None,
            rows: Vec::new(),
            chosen: HashSet::new(),
            checks: HashMap::new(),
            queue: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _changes: [
                cx.subscribe(&catalogs, |this, _, event, cx| {
                    let CatalogEvent::Changed(id) = event;
                    if this.connection == Some(*id) {
                        this.look(cx);
                    }
                }),
                cx.subscribe(&all, |this, _, event, cx| {
                    let LinksEvent::Changed(place) = event;
                    let own = this.connection.and_then(|id| links::place(id, cx));
                    if own.as_ref() == Some(place) {
                        this.look(cx);
                    }
                }),
                cx.observe(&connections, |_, _, cx| cx.notify()),
            ],
        };
        this.want(cx);
        this.look(cx);
        this
    }

    fn save(&self, _: &App) -> Saved {
        Saved {
            connection: self.connection,
            ..Saved::default()
        }
    }

    fn title(&self, _: &App) -> SharedString {
        "Virtual keys".into()
    }

    fn icon(&self) -> IconName {
        IconName::Link2
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl VirtualKeys {
    /// Whether all schemas have been looked at.
    #[cfg(test)]
    pub fn is_ready(&self, cx: &App) -> bool {
        self.looking.is_none() && self.seen.is_some() && !self.is_reading(cx)
    }

    #[cfg(test)]
    pub fn proposals(&self) -> &[Proposal] {
        &self.proposals
    }

    #[cfg(test)]
    pub fn found(&self, key: &VirtualKey) -> Option<&Result<u64, String>> {
        match self.checks.get(key)? {
            Check::Done(found) => Some(found),
            Check::Running(_) => None,
        }
    }

    fn is_reading(&self, cx: &App) -> bool {
        let catalogs = State::global(cx).catalogs.read(cx);
        self.connection.is_some_and(|id| catalogs.is_reading(id))
    }

    fn want(&self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection {
            let catalogs = State::global(cx).catalogs.clone();
            cx.defer(move |cx| catalogs.update(cx, |catalogs, cx| catalogs.want_all(id, cx)));
        }
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(connection) = self.connection else {
            return;
        };
        let keys = links::keys(connection, cx);
        let catalog = State::global(cx).catalogs.read(cx).catalog(connection);
        // Without a connection the keys can still be seen, and removed.
        let catalog = catalog.unwrap_or_default();
        if let Some((known, had)) = &self.seen
            && Arc::ptr_eq(known, &catalog)
            && Arc::ptr_eq(had, &keys)
        {
            return;
        }
        // The names of the schemas come first, and then what is in them.
        if self
            .seen
            .as_ref()
            .is_none_or(|(known, _)| known.schemas.is_empty())
            && !catalog.schemas.is_empty()
        {
            self.want(cx);
        }
        self.seen = Some((catalog.clone(), keys.clone()));
        let found = cx.background_spawn(async move {
            let proposals = propose_keys(&catalog, &keys, None);
            let keys = keys.iter().map(|key| {
                let is_there = catalog.schemas.is_empty() || key.fits(&catalog) != Some(false);
                (key.clone(), is_there)
            });
            (proposals, keys.collect::<Vec<_>>())
        });
        self.looking = Some(cx.spawn(async move |this, cx| {
            let (proposals, keys) = found.await;
            let _ = this.update(cx, |this, cx| {
                this.looking = None;
                this.fill(proposals, keys);
                cx.notify();
            });
        }));
    }

    fn fill(&mut self, proposals: Vec<Proposal>, keys: Vec<(VirtualKey, bool)>) {
        self.rows.clear();
        if !keys.is_empty() {
            self.rows.push(Row::Names);
        } else {
            self.rows.push(Row::Hint(
                "None yet. Add one here, or draw it in a diagram from column to column.",
            ));
        }
        self.rows
            .extend(keys.into_iter().map(|(key, fits)| Row::Key(key, fits)));
        self.rows
            .push(Row::Title("Suggested by names and types".into()));
        if proposals.is_empty() {
            self.rows.push(Row::Hint("Nothing more was found."));
        }
        self.rows
            .extend(proposals.iter().cloned().map(Row::Proposal));
        let is_there = |key: &VirtualKey| proposals.iter().any(|proposal| proposal.key == *key);
        self.chosen.retain(is_there);
        self.proposals = proposals;
    }

    pub fn check(&mut self, keys: impl IntoIterator<Item = VirtualKey>, cx: &mut Context<Self>) {
        for key in keys {
            if !self.queue.contains(&key)
                && !matches!(self.checks.get(&key), Some(Check::Running(_)))
            {
                self.checks.remove(&key);
                self.queue.push(key);
            }
        }
        self.check_next(cx);
    }

    fn running(&self) -> usize {
        let checks = self.checks.values();
        checks
            .filter(|check| matches!(check, Check::Running(_)))
            .count()
    }

    fn check_next(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let connections = State::global(cx).connections.read(cx);
        let connection = self
            .connection
            .and_then(|id| connections.connection(id))
            .cloned();
        let Some(connection) = connection else {
            return self.queue.clear();
        };
        while self.running() < AT_ONCE && !self.queue.is_empty() {
            let key = self.queue.remove(0);
            let (connection, checked) = (connection.clone(), key.clone());
            let work = cx.spawn(async move |this, cx| {
                let found = count_orphans(connection, checked.clone()).await;
                let _ = this.update(cx, |this, cx| {
                    this.checks.insert(checked, Check::Done(found));
                    this.check_next(cx);
                });
            });
            self.checks.insert(key, Check::Running(work));
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.queue.clear();
        self.checks
            .retain(|_, check| matches!(check, Check::Done(_)));
        cx.notify();
    }

    fn add_chosen(&mut self, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection {
            add(connection, self.chosen.drain().collect(), cx);
        }
    }

    fn connect(&self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let look = *cx.look();
        let line = h_flex().h(size(LINE)).w_full().gap(size(10.)).body();
        // Each takes as much as the others with the same share.
        let cell = |share: f32| {
            let mut cell = div().flex_basis(px(0.)).min_w_0().truncate();
            cell.style().flex_grow = Some(share);
            cell
        };
        let (key, note, is_there, proposal) = match &self.rows[ix] {
            Row::Names => {
                return line
                    .px(size(12.))
                    .rounded_t(size(14.))
                    .bg(look.window)
                    .title_font()
                    .text_color(look.quiet)
                    .child(cell(3.).child("Table"))
                    .child(cell(2.).child("Columns"))
                    .child(cell(4.).child("Points to"))
                    .child(div().w(size(ENDS)).flex_shrink_0())
                    .into_any_element();
            }
            Row::Title(title) => {
                return line
                    .items_end()
                    .pb(size(8.))
                    .child(div().part_title().child(title.clone()))
                    .into_any_element();
            }
            Row::Hint(hint) => {
                return line.text_color(look.quiet).child(*hint).into_any_element();
            }
            Row::Key(key, true) => (key, None, true, false),
            Row::Key(key, false) => (key, Some("A table or column is gone"), false, false),
            Row::Proposal(proposal) => {
                let note = (!proposal.is_likely).then_some("maybe");
                (&proposal.key, note, true, true)
            }
        };
        let is_open = self.connection.is_some_and(|id| {
            State::global(cx)
                .connections
                .read(cx)
                .connection(id)
                .is_some()
        });
        let is_waiting = self.queue.contains(key);
        let state = match self.checks.get(key) {
            None if is_waiting => Some(
                div()
                    .text_color(look.quiet)
                    .child("waiting")
                    .into_any_element(),
            ),
            None => None,
            Some(Check::Running(_)) => Some(Spinner::new().xsmall().into_any_element()),
            Some(Check::Done(found)) => {
                let color = if matches!(found, Ok(0)) {
                    look.success
                } else {
                    look.danger
                };
                let text = result(found);
                Some(
                    div()
                        .id("result")
                        .max_w(size(320.))
                        .min_w_0()
                        .small_text()
                        .truncate()
                        .text_color(color)
                        .child(text)
                        .into_any_element(),
                )
            }
        };
        let (checked, own, chosen) = (key.clone(), key.clone(), key.clone());
        let is_chosen = self.chosen.contains(key);
        let label = format!(
            "{} refers to {}",
            side(&key.table, &key.columns),
            side(&key.references, &key.referenced_columns)
        );
        let note = note.map(|note| {
            div()
                .flex_shrink_0()
                .small_text()
                .text_color(if is_there { look.quiet } else { look.danger })
                .child(note)
        });
        let check = ui::ghost_button("check", "Check")
            .disabled(!is_open || !is_there)
            .tooltip("Counts rows that refer to nothing")
            .on_click(cx.listener(move |this, _, _, cx| {
                this.check([checked.clone()], cx);
            }));
        if !proposal {
            let is_last = !matches!(self.rows.get(ix + 1), Some(Row::Key(..)));
            let references = side(&key.references, &key.referenced_columns);
            return line
                .id(ix)
                .role(Role::ListItem)
                .aria_label(label)
                .px(size(12.))
                .bg(look.window)
                .border_t_1()
                .border_color(look.row_line)
                .hover(move |this| this.bg(look.raised))
                .when(is_last, |this| this.rounded_b(size(14.)))
                .child(cell(3.).child(key.table.to_string()))
                .child(cell(2.).child(key.columns.join(", ")))
                .child(cell(4.).child(references))
                .child(
                    h_flex()
                        .w(size(ENDS))
                        .flex_shrink_0()
                        .justify_end()
                        .gap(size(4.))
                        .children(note)
                        .children(state)
                        .child(check)
                        .child(ui::ghost_button("remove", "Remove").on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(id) = this.connection {
                                    remove(id, &own, cx);
                                }
                            },
                        ))),
                )
                .into_any_element();
        }
        let mono = cx.theme().mono_font_family.clone();
        let name = move |text: String| {
            div()
                .min_w_0()
                .truncate()
                .font_family(mono.clone())
                .small_text()
                .child(text)
        };
        let choose = Checkbox::new("chosen")
            .checked(is_chosen)
            .accessibility_label(SharedString::from(label))
            .on_click(cx.listener(move |this, on: &bool, _, cx| {
                match on {
                    true => drop(this.chosen.insert(chosen.clone())),
                    false => drop(this.chosen.remove(&chosen)),
                }
                cx.notify();
            }));
        let card = h_flex()
            .w_full()
            .h_full()
            .px(size(12.))
            .gap(size(10.))
            .rounded(size(14.))
            .bg(look.window)
            .child(choose)
            .child(
                Icon::new(IconName::Link2)
                    .size(size(16.))
                    .text_color(look.rows),
            )
            .child(name(side(&key.table, &key.columns)))
            .child(
                Icon::new(IconName::ArrowRight)
                    .size(size(14.))
                    .text_color(look.quiet),
            )
            .child(name(side(&key.references, &key.referenced_columns)))
            .children(note)
            .children(state)
            .child(ui::gap())
            .child(check)
            .child(ui::plain_button("add", "Use it").on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(id) = this.connection {
                        add(id, vec![own.clone()], cx);
                    }
                },
            )));
        // The distance between two cards.
        line.id(ix).pb(size(4.)).child(card).into_any_element()
    }
}

impl Focusable for VirtualKeys {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for VirtualKeys {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_open = self.connection.is_some_and(|id| {
            State::global(cx)
                .connections
                .read(cx)
                .connection(id)
                .is_some()
        });
        let is_busy = self.looking.is_some() || self.is_reading(cx);
        let is_checking = self.running() > 0 || !self.queue.is_empty();
        let count = self.chosen.len();
        let likely = self.proposals.iter().filter(|proposal| proposal.is_likely);
        let likely: Vec<VirtualKey> = likely.map(|proposal| proposal.key.clone()).collect();
        let look = *cx.look();
        let are_all_likely = likely.iter().all(|key| self.chosen.contains(key));
        let page = cx.weak_entity();
        let bar = ui::bar()
            .child(
                div()
                    .flex_shrink_0()
                    .part_title()
                    .text_size(size(16.))
                    .px(size(4.))
                    .child("Virtual keys"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .body()
                    .text_color(look.quiet)
                    .child(
                        "Only Otterbase knows them. They work in tables, in completion, and in \
                         diagrams, and nothing changes in the database.",
                    ),
            )
            .when(is_busy, |bar| bar.child(Spinner::new().small()))
            .when(is_checking, |bar| {
                bar.child(
                    ui::plain_button("stop", "Stop checking")
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                )
            })
            .when(count > 0, |bar| {
                bar.child(
                    ui::plain_button(
                        "add-chosen",
                        format!("Use {}", ui::count(count, "key", "keys")),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.add_chosen(cx))),
                )
            })
            .child(match is_open {
                false => ui::primary_button("connect", "Connect")
                    .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                true => ui::primary_button("new", "Add key")
                    .icon(IconName::Plus)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(id) = this.connection {
                            window.defer(cx, move |window, cx| {
                                ask(id, Start::default(), window, cx);
                            });
                        }
                    })),
            })
            .when(!are_all_likely || count > 0, |bar| {
                bar.child(ui::menus::more_button(
                    "more",
                    move |_, _| {
                        let (page, likely) = (page.clone(), likely.clone());
                        let choose = Entry::new("Choose all likely ones", "keys", {
                            let page = page.clone();
                            move |_, cx| {
                                let _ = page.update(cx, |this, cx| {
                                    this.chosen = likely.iter().cloned().collect();
                                    cx.notify();
                                });
                            }
                        });
                        let check = Entry::new("Check chosen", "keys", move |_, cx| {
                            let _ = page.update(cx, |this, cx| {
                                let order = this.proposals.iter().map(|p| p.key.clone());
                                let chosen: Vec<_> =
                                    order.filter(|key| this.chosen.contains(key)).collect();
                                this.check(chosen, cx);
                            });
                        });
                        let choose = (!are_all_likely).then_some(choose);
                        let check = (count > 0 && is_open).then_some(check);
                        choose.into_iter().chain(check).collect()
                    },
                    cx,
                ))
            });
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px(size(20.))
                    .py(size(8.))
                    .child(
                        uniform_list(
                            "keys",
                            self.rows.len(),
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                let range = range.start..range.end.min(this.rows.len());
                                range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}
