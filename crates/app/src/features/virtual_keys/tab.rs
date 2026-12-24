use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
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
    ui,
};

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
        self.rows.push(Row::Title("Your virtual keys".into()));
        if keys.is_empty() {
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
        let theme = cx.theme();
        let (muted, danger, success) = (theme.muted_foreground, theme.danger, theme.success);
        let line = h_flex().h(px(30.)).w_full().px_3().gap_2().text_sm();
        let (key, note, is_there, proposal) = match &self.rows[ix] {
            Row::Title(title) => {
                return line
                    .items_end()
                    .pb_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.clone())
                    .into_any_element();
            }
            Row::Hint(hint) => {
                return line.text_color(muted).child(*hint).into_any_element();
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
            None if is_waiting => Some(div().text_color(muted).child("waiting").into_any_element()),
            None => None,
            Some(Check::Running(_)) => Some(Spinner::new().xsmall().into_any_element()),
            Some(Check::Done(found)) => {
                let color = if matches!(found, Ok(0)) {
                    success
                } else {
                    danger
                };
                let text = result(found);
                Some(
                    div()
                        .id("result")
                        .max_w(px(320.))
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
        line.id(ix)
            .map(|this| match proposal {
                true => this.child(
                    Checkbox::new("chosen")
                        .checked(is_chosen)
                        .accessibility_label(SharedString::from(label))
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            match on {
                                true => drop(this.chosen.insert(chosen.clone())),
                                false => drop(this.chosen.remove(&chosen)),
                            }
                            cx.notify();
                        })),
                ),
                false => this.child(Icon::new(IconName::Link2).small().text_color(muted)),
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(side(&key.table, &key.columns)),
            )
            .child(Icon::new(IconName::ArrowRight).xsmall().text_color(muted))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(side(&key.references, &key.referenced_columns)),
            )
            .children(note.map(|note| {
                div()
                    .flex_shrink_0()
                    .text_color(if is_there { muted } else { danger })
                    .child(note)
            }))
            .child(div().flex_1())
            .children(state)
            .child(
                Button::new("check")
                    .label("Check")
                    .xsmall()
                    .ghost()
                    .disabled(!is_open || !is_there)
                    .tooltip("Counts rows that refer to nothing")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.check([checked.clone()], cx);
                    })),
            )
            .child(match proposal {
                true => Button::new("add")
                    .label("Add")
                    .xsmall()
                    .outline()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(id) = this.connection {
                            add(id, vec![own.clone()], cx);
                        }
                    })),
                false => Button::new("remove")
                    .label("Remove")
                    .xsmall()
                    .outline()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(id) = this.connection {
                            remove(id, &own, cx);
                        }
                    })),
            })
            .into_any_element()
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
        let has_proposals = !self.proposals.is_empty();
        let likely = self.proposals.iter().filter(|proposal| proposal.is_likely);
        let likely: Vec<VirtualKey> = likely.map(|proposal| proposal.key.clone()).collect();
        let theme = cx.theme();
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .p_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("new")
                            .label("New virtual key")
                            .icon(IconName::Plus)
                            .small()
                            .outline()
                            .disabled(!is_open)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(id) = this.connection {
                                    window.defer(cx, move |window, cx| {
                                        ask(id, Start::default(), window, cx);
                                    });
                                }
                            })),
                    )
                    .when(has_proposals, |bar| {
                        bar.child(
                            Button::new("likely")
                                .label("Choose all likely ones")
                                .small()
                                .ghost()
                                .disabled(likely.is_empty())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.chosen = likely.iter().cloned().collect();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("check-chosen")
                                .label("Check chosen")
                                .small()
                                .ghost()
                                .disabled(count == 0 || !is_open)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let order = this.proposals.iter().map(|p| p.key.clone());
                                    let chosen: Vec<_> =
                                        order.filter(|key| this.chosen.contains(key)).collect();
                                    this.check(chosen, cx);
                                })),
                        )
                        .child(
                            Button::new("add-chosen")
                                .label(match count {
                                    0 => "Add chosen".to_owned(),
                                    count => format!("Add {}", ui::count(count, "key", "keys")),
                                })
                                .small()
                                .primary()
                                .disabled(count == 0)
                                .on_click(cx.listener(|this, _, _, cx| this.add_chosen(cx))),
                        )
                    })
                    .child(div().flex_1())
                    .when(is_busy, |bar| bar.child(Spinner::new().small()))
                    .when(is_checking, |bar| {
                        bar.child(
                            Button::new("stop")
                                .label("Stop checking")
                                .small()
                                .outline()
                                .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                        )
                    })
                    .when(!is_open, |bar| {
                        bar.child(
                            Button::new("connect")
                                .label("Connect")
                                .small()
                                .primary()
                                .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_3()
                    .pt_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(
                        "Relations that only Otterbase knows. They work in tables, in completion, \
                         and in diagrams, and nothing changes in the database.",
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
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
