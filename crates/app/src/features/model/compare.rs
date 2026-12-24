//! A model next to a database: what differs, and bringing either side up to
//! date.

use std::{collections::BTreeSet, rc::Rc, sync::Arc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::{Catalog, Introspect, ObjectName, Schemas},
    ddl::{Baseline, Plan},
    model::{Comparison, Difference, State as Side},
};
use uuid::Uuid;

use super::document::ModelDocument;
use crate::{
    features::design::{
        pane::{Pane, review},
        runner::{Runner, RunnerEvent, Work},
    },
    state::State,
    ui,
};

const ROW: Pixels = px(30.);

pub struct Compare {
    document: WeakEntity<ModelDocument>,
    connection: Uuid,
    /// The schema there that the only one of the model stands for.
    schema: Option<String>,
    reading: Reading,
    chosen: BTreeSet<ObjectName>,
    /// The row whose differences are shown.
    selected: Option<usize>,
    pane: Entity<Pane>,
    runner: Entity<Runner>,
    planning: Option<Task<()>>,
    /// What was just brought into the database.
    applied: Option<BTreeSet<ObjectName>>,
    message: Option<SharedString>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    _events: [Subscription; 2],
}

enum Reading {
    Now(#[allow(dead_code, reason = "dropping it stops the work")] Task<()>),
    Failed(SharedString),
    Done(Arc<Comparison>),
}

/// Everything there, as views and the like can stand in any schema.
fn what() -> Introspect {
    Introspect {
        schemas: Schemas::User,
        definitions: true,
        ..Introspect::default()
    }
}

impl Compare {
    pub fn new(
        document: WeakEntity<ModelDocument>,
        connection: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let runner = cx.new(|_| Runner::default());
        let events = [
            cx.subscribe_in(&runner, window, Self::ran),
            cx.observe(&runner, |_, _, cx| cx.notify()),
        ];
        let this = Self {
            document,
            connection,
            schema: None,
            reading: Reading::Now(Task::ready(())),
            chosen: BTreeSet::new(),
            selected: None,
            pane: cx.new(|cx| Pane::new(window, cx)),
            runner,
            planning: None,
            applied: None,
            message: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            _events: events,
        };
        this.focus.focus(window, cx);
        // The document is still busy with making this.
        cx.defer_in(window, |this, window, cx| this.read(window, cx));
        this
    }

    pub fn is_running(&self, cx: &App) -> bool {
        self.runner.read(cx).is_running()
    }

    #[cfg(test)]
    pub fn found(&self) -> Option<&[Difference]> {
        match &self.reading {
            Reading::Done(comparison) if self.planning.is_none() => Some(&comparison.differences),
            _ => None,
        }
    }

    fn differences(&self) -> &[Difference] {
        match &self.reading {
            Reading::Done(comparison) => &comparison.differences,
            _ => &[],
        }
    }

    /// Reads the database, and compares it with the model as it is now.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.document.upgrade() else {
            return;
        };
        let model = document.read(cx).model().clone();
        let own = match model.catalog.schemas.as_slice() {
            [one] => Some(one.name.clone()),
            _ => None,
        };
        let pair = own.zip(self.schema.clone());
        let (connection, applied) = (self.connection, self.applied.take());
        let connections = State::global(cx).connections.clone();
        let opened = connections.update(cx, |connections, cx| connections.open(connection, cx));
        let work = cx.spawn_in(window, async move |this, cx| {
            let read = async {
                let open = match opened.recv().await {
                    Ok(Ok(open)) => open,
                    Ok(Err(error)) => return Err(error.message),
                    Err(_) => return Err("Connecting was stopped.".into()),
                };
                let major = open.server().major;
                let now = match open.introspect(what()).recv().await {
                    Ok(Ok(now)) => now,
                    Ok(Err(error)) => return Err(error.message),
                    Err(_) => return Err("The connection was closed.".into()),
                };
                let ddl = open.dialect().ddl();
                let compare = cx.background_spawn(async move {
                    let ddl = ddl.ok_or("Tables of this database can't be changed here yet.")?;
                    let compare = |model: &otterbase_core::model::Model| {
                        let pair = pair.as_ref().map(|(own, there)| (&**own, &**there));
                        Comparison::new(ddl, major, model, &now, pair)
                            .ok_or("Tables of this database can't be changed here yet.")
                    };
                    let comparison = compare(&model)?;
                    let Some(applied) = applied else {
                        return Ok((comparison, None));
                    };
                    let settled = comparison.settle(&model, &applied);
                    Ok::<_, String>((compare(&settled)?, Some(settled)))
                });
                compare.await
            };
            let found = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.selected = None;
                match found {
                    Err(error) => this.reading = Reading::Failed(error.into()),
                    Ok((comparison, settled)) => {
                        // Nobody wants to lose tables by default.
                        let usual = comparison.differences.iter();
                        let usual = usual.filter(|one| one.state != Side::Extra);
                        this.chosen = usual.map(|one| one.object.name.clone()).collect();
                        this.reading = Reading::Done(Arc::new(comparison));
                        if let (Some(settled), Some(document)) = (settled, this.document.upgrade())
                        {
                            document.update(cx, |document, cx| {
                                let _ = document.change(
                                    |model| {
                                        *model = settled;
                                        Ok(())
                                    },
                                    window,
                                    cx,
                                );
                            });
                        }
                    }
                }
                this.write(window, cx);
                cx.notify();
            });
        });
        self.reading = Reading::Now(work);
        cx.notify();
    }

    fn again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        self.runner.update(cx, Runner::clear);
        self.read(window, cx);
    }

    /// Works out the SQL for what is chosen.
    fn write(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Reading::Done(comparison) = &self.reading else {
            self.planning = None;
            return;
        };
        let (comparison, chosen) = (comparison.clone(), self.chosen.clone());
        let plan = cx.background_spawn(async move {
            match chosen.is_empty() {
                true => Plan::default(),
                false => comparison.plan(&chosen),
            }
        });
        self.planning = Some(cx.spawn_in(window, async move |this, cx| {
            let plan = Rc::new(plan.await);
            let _ = this.update_in(cx, |this, window, cx| {
                this.planning = None;
                let nothing = match this.differences().is_empty() {
                    true => "The model and the database are the same.",
                    false => "Nothing is chosen.",
                };
                this.pane.update(cx, |pane, cx| {
                    pane.set(Ok(plan), nothing, window, cx);
                });
                cx.notify();
            });
        }));
    }

    fn choose(&mut self, name: &ObjectName, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chosen.remove(name) {
            self.chosen.insert(name.clone());
        }
        self.write(window, cx);
        cx.notify();
    }

    fn choose_all(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        let names = self.differences().iter().map(|one| one.object.name.clone());
        self.chosen = names.filter(|_| all).collect();
        self.write(window, cx);
        cx.notify();
    }

    fn is_busy(&self, cx: &App) -> bool {
        self.planning.is_some() || !matches!(self.reading, Reading::Done(_)) || self.is_running(cx)
    }

    /// Brings the database up to date, after showing how.
    pub fn change_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self
            .pane
            .read(cx)
            .plan
            .clone()
            .filter(|_| !self.is_busy(cx))
        else {
            return;
        };
        let Reading::Done(comparison) = &self.reading else {
            return;
        };
        let baseline = Arc::new(comparison.now().clone());
        let (this, connection) = (cx.weak_entity(), self.connection);
        let title = format!("Change the database “{}”?", self.name(cx));
        let shown = plan.clone();
        let yes = move |seen: bool, cx: &mut App| {
            let work = Work {
                connection,
                plan: (*plan).clone(),
                baseline: Some(Baseline {
                    what: what(),
                    catalog: baseline.clone(),
                }),
                seen,
            };
            let _ = this.update(cx, |this, cx| {
                this.message = None;
                this.runner.update(cx, |runner, cx| runner.start(work, cx));
            });
        };
        review(title, "Change", Some(connection), shown, window, cx, yes);
    }

    fn ran(
        &mut self,
        _: &Entity<Runner>,
        event: &RunnerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            RunnerEvent::Done => {
                self.applied = Some(self.chosen.clone());
                self.read(window, cx);
            }
            RunnerEvent::Changed(_) => {
                let text = "Somebody else has changed the database meanwhile, so nothing was \
                            done. This is how it differs now.";
                self.message = Some(text.into());
                self.read(window, cx);
            }
            RunnerEvent::Failed(failure) if failure.partly => self.read(window, cx),
            RunnerEvent::Failed(_) => {}
        }
        cx.notify();
    }

    /// Brings the model up to date.
    pub fn change_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy(cx) || self.chosen.is_empty() {
            return;
        }
        let gone = self
            .differences()
            .iter()
            .filter(|one| one.state == Side::Missing && self.chosen.contains(&one.object.name));
        let gone: Vec<String> = gone.map(|one| one.object.name.name.clone()).collect();
        if gone.is_empty() {
            return self.take(window, cx);
        }
        let this = cx.weak_entity();
        let text = format!(
            "The database doesn't have these, so they go from the model: {}. You can undo that.",
            gone.join(", ")
        );
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            alert
                .title("Change the model?")
                .description(text.clone())
                .ok_text("Change")
                .show_cancel(true)
                .on_ok(move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| this.take(window, cx));
                    true
                })
        });
    }

    fn take(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Reading::Done(comparison), Some(document)) = (&self.reading, self.document.upgrade())
        else {
            return;
        };
        let (comparison, chosen) = (comparison.clone(), self.chosen.clone());
        document.update(cx, |document, cx| {
            let _ = document.change(
                |model| {
                    *model = comparison.take(model, &chosen);
                    Ok(())
                },
                window,
                cx,
            );
        });
        self.read(window, cx);
    }

    fn name(&self, cx: &App) -> String {
        let connections = State::global(cx).connections.read(cx);
        let profile = connections.profile(self.connection);
        profile.map(|p| p.name.clone()).unwrap_or_default()
    }

    // --- What it looks like ---

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let connections = State::global(cx).connections.read(cx);
        let environment = connections.profile(self.connection).map(|p| p.environment);
        let own = self.document.upgrade().and_then(|document| {
            match document.read(cx).model().catalog.schemas.as_slice() {
                [one] => Some(one.name.clone()),
                _ => None,
            }
        });
        let known: Option<Arc<Catalog>> =
            State::global(cx).catalogs.read(cx).catalog(self.connection);
        let schemas: Vec<String> = known
            .iter()
            .flat_map(|catalog| &catalog.schemas)
            .filter(|schema| !schema.system)
            .map(|schema| schema.name.clone())
            .collect();
        let this = cx.weak_entity();
        h_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("back")
                    .icon(IconName::ArrowLeft)
                    .label("Model")
                    .small()
                    .ghost()
                    .disabled(self.is_running(cx))
                    .on_click(cx.listener(|this, _, window, cx| this.leave(window, cx))),
            )
            .child(
                div()
                    .text_sm()
                    .min_w_0()
                    .truncate()
                    .child(format!("Compared with {}", self.name(cx))),
            )
            .children(environment.and_then(ui::environment_tag))
            .when_some(own, |bar, own| {
                let current = self.schema.clone().unwrap_or(own);
                let label = format!("Schema {current}");
                bar.child(
                    Button::new("schema")
                        .label(label)
                        .small()
                        .outline()
                        .dropdown_caret(true)
                        .disabled(self.is_busy(cx))
                        .tooltip("The schema there to compare with")
                        .dropdown_menu(move |menu, _, _| {
                            let menu = menu.scrollable(schemas.len() > 12).max_h(px(420.));
                            schemas.iter().fold(menu, |menu, name| {
                                let (this, name) = (this.clone(), name.clone());
                                let item = PopupMenuItem::new(name.clone())
                                    .checked(name == current)
                                    .on_click(move |_, window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.schema = Some(name.clone());
                                            this.again(window, cx);
                                        });
                                    });
                                menu.item(item)
                            })
                        }),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("again")
                    .icon(IconName::RefreshCw)
                    .small()
                    .ghost()
                    .tooltip("Compare again")
                    .disabled(self.is_running(cx))
                    .on_click(cx.listener(|this, _, window, cx| this.again(window, cx))),
            )
            .child(
                Button::new("to-model")
                    .label("Change the model")
                    .small()
                    .outline()
                    .tooltip("Take over what is chosen from the database")
                    .disabled(self.is_busy(cx) || self.chosen.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.change_model(window, cx))),
            )
            .child(
                Button::new("to-database")
                    .label("Change the database")
                    .small()
                    .primary()
                    .tooltip("Run the SQL that is shown here")
                    .disabled(self.is_busy(cx) || self.pane.read(cx).plan.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.change_database(window, cx))),
            )
    }

    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let document = self.document.clone();
        window.defer(cx, move |window, cx| {
            let _ = document.update(cx, |document, cx| document.end_compare(window, cx));
        });
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(one) = self.differences().get(ix) else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let (icon, color, text) = match one.state {
            Side::Missing => (IconName::Plus, theme.success, "Only in the model"),
            Side::Different => (IconName::Pencil, theme.warning, "Different"),
            Side::Extra => (IconName::Minus, theme.danger, "Only in the database"),
        };
        let text = match &one.was {
            Some(was) => format!("{text}, was {}", was.name),
            None => text.to_owned(),
        };
        let name = one.object.name.clone();
        let label = one.object.name.to_string();
        let is_selected = self.selected == Some(ix);
        let (active, hover) = (theme.list_active, theme.list_hover);
        h_flex()
            .id(("difference", ix))
            .w_full()
            .h(ROW)
            .px_3()
            .gap_2()
            .text_sm()
            .when(is_selected, |row| row.bg(active))
            .when(!is_selected, |row| row.hover(|row| row.bg(hover)))
            .child(
                Checkbox::new(("chosen", ix))
                    .accessibility_label(SharedString::from(label.clone()))
                    .checked(self.chosen.contains(&name))
                    .disabled(self.is_running(cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.choose(&name, window, cx);
                    })),
            )
            .child(Icon::new(icon).xsmall().text_color(color))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(text),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = (this.selected != Some(ix)).then_some(ix);
                cx.notify();
            }))
            .into_any_element()
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let count = self.differences().len();
        let all = self.chosen.len() == count;
        let theme = cx.theme();
        let (border, muted, mono) = (
            theme.border,
            theme.muted_foreground,
            theme.mono_font_family.clone(),
        );
        let head = h_flex()
            .flex_shrink_0()
            .h(ROW)
            .px_3()
            .gap_2()
            .text_xs()
            .text_color(muted)
            .border_b_1()
            .border_color(border)
            .child(
                Checkbox::new("all")
                    .accessibility_label("All")
                    .checked(all)
                    .disabled(self.is_running(cx))
                    .on_click(cx.listener(|this, on: &bool, window, cx| {
                        this.choose_all(*on, window, cx);
                    })),
            )
            .child(ui::count(count, "difference", "differences"));
        let details = self.selected.and_then(|ix| self.differences().get(ix));
        let details = details.map(|one| {
            v_flex()
                .flex_shrink_0()
                .max_h(px(260.))
                .border_t_1()
                .border_color(border)
                .child(
                    div()
                        .px_3()
                        .pt_2()
                        .text_xs()
                        .text_color(muted)
                        .child("What the database would need"),
                )
                .child(
                    div()
                        .id("details")
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .text_xs()
                        .font_family(mono)
                        .children(one.sql.lines().map(|line| {
                            // Lines that start with spaces keep them.
                            div().child(line.replace("  ", "\u{a0}\u{a0}"))
                        })),
                )
        });
        v_flex()
            .w(px(400.))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(border)
            .child(head)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list(
                            "differences",
                            count,
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
            .children(details)
    }
}

impl Focusable for Compare {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Compare {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let runner = self.runner.read(cx);
        let has_news = runner.is_running() || runner.error().is_some();
        let border = cx.theme().border;
        let hint = v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .text_color(cx.theme().muted_foreground);
        let view = v_flex()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !this.is_running(cx) {
                    this.leave(window, cx);
                }
            }))
            .child(self.header(cx))
            .children(self.message.clone().map(|text| ui::banner(text, false, cx)))
            .when(has_news, |view| {
                view.child(
                    div()
                        .flex_shrink_0()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(border)
                        .child(self.runner.clone()),
                )
            });
        match &self.reading {
            Reading::Now(_) => view.child(hint.child(Spinner::new())),
            Reading::Failed(error) => view.child(ui::banner(error.clone(), true, cx)),
            Reading::Done(comparison) if comparison.differences.is_empty() => view.child(
                hint.child(Icon::new(IconName::CircleCheck).large())
                    .child("The model and the database are the same."),
            ),
            Reading::Done(_) => view.child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.list(cx))
                    .child(div().flex_1().min_w_0().h_full().child(self.pane.clone())),
            ),
        }
    }
}
