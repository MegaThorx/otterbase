//! The page that compares definitions, and changes one side to be like the
//! other.

use std::{collections::HashSet, rc::Rc, sync::Arc};

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Sizable as _, h_flex, menu::DropdownMenu as _,
        resizable::resizable_panel, spinner::Spinner, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Environment,
    catalog::ObjectRef,
    compare::{CompareSchemas, Migration, Other, SchemaDiff, SchemaPair, State as Difference},
    compare::{Suggestion, Then, Wanted},
    ddl::{Baseline, ChangeOptions, Plan},
    transfer::{Compression, Job, Output, Report, Running, Target},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    dialogs::{AskFile, Saving, ask_file},
    load::{self, Ask, Compared, INCLUDE},
    side::{
        Chosen, Kind, Side, SideChanged, Takes, bottom_bar, connection_name, connections, names,
        sides_card,
    },
};
use crate::{
    features::{
        design::{self, Pane, Runner, RunnerEvent, Work},
        schedule,
        transfer::run,
    },
    registry::{Document, DocumentEvent, Saved},
    state::State,
    ui::{
        self, ActiveLook as _, Choice, Letters as _, NoteKind, Scene,
        diff::{DiffTree, DiffTreeEvent, SideBySide},
        menus::Entry,
        size,
    },
};

/// How many suggestions stand there at a time.
const SUGGESTIONS: usize = 3;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Kept {
    pub now: Chosen,
    pub wanted: Chosen,
    server: Option<Uuid>,
    by_hand: Vec<(String, Option<String>)>,
}

impl Kept {
    pub fn new(now: Chosen, wanted: Chosen) -> Self {
        Self {
            now,
            wanted,
            ..Self::default()
        }
    }

    pub fn saved(&self) -> Saved {
        Saved {
            connection: self.now.connection,
            state: serde_json::to_value(self).unwrap_or_default(),
            text: String::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Definitions,
    Script,
    Back,
}

/// The script for what is ticked.
struct Ready {
    migration: Migration,
    objects: usize,
    drawn_in: usize,
}

pub struct SchemasPage {
    /// Of the side that changes.
    connection: Option<Uuid>,
    now: Entity<Side>,
    wanted: Entity<Side>,
    server: Choice<Option<Uuid>>,
    by_hand: Vec<(String, Option<String>)>,
    compared: Option<Compared>,
    /// What both sides were when they were compared.
    asked: Option<Ask>,
    comparing: Option<Task<()>>,
    step: SharedString,
    error: Option<SharedString>,
    suggestions: Vec<Suggestion>,
    /// Those that the user said no to.
    refused: HashSet<(ObjectRef, String)>,
    tree: Entity<DiffTree>,
    texts: Entity<SideBySide>,
    page: Page,
    ready: Option<Ready>,
    writing: Option<Task<()>>,
    script: Entity<Pane>,
    back: Entity<Pane>,
    runner: Entity<Runner>,
    focus: FocusHandle,
}

impl EventEmitter<DocumentEvent> for SchemasPage {}

impl Document for SchemasPage {
    const KIND: &'static str = "compare.schemas";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let kept: Kept = serde_json::from_value(saved.state).unwrap_or_default();
        let takes = Takes::Definitions;
        let connection = kept.now.connection;
        let now = cx.new(|cx| Side::new("Change", takes, kept.now, window, cx));
        let wanted = cx.new(|cx| Side::new("to be like", takes, kept.wanted, window, cx));
        for side in [&now, &wanted] {
            cx.subscribe(side, |this, _, _: &SideChanged, cx| {
                this.by_hand.clear();
                this.connection = this.now.read(cx).chosen(cx).connection;
                this.forget(cx);
                cx.emit(DocumentEvent::Changed);
            })
            .detach();
        }
        let server = Choice::new(connections(cx), window, cx);
        server.select(kept.server, window, cx);
        cx.observe(server.state(), |_, _, cx| cx.notify()).detach();
        let tree = cx.new(|cx| DiffTree::new(window, cx));
        cx.subscribe(&tree, |this, _, event, cx| match event {
            DiffTreeEvent::Selected => this.show_texts(cx),
            DiffTreeEvent::Ticked => {
                this.runner.update(cx, Runner::clear);
                this.write(cx);
            }
            DiffTreeEvent::Rejected(object, column) => {
                let (object, column) = (object.clone(), column.clone());
                this.rename(move |diff| diff.reject(&object, column.as_deref()), cx);
            }
        })
        .detach();
        let runner = cx.new(|_| Runner::default());
        cx.observe(&runner, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&runner, |this, _, event, cx| match event {
            RunnerEvent::Done => this.compare(cx),
            RunnerEvent::Changed(_) => {
                this.compare(cx);
                this.error = Some(
                    "Somebody has changed this side since it was compared, so nothing ran. \
                     This is how it is now."
                        .into(),
                );
            }
            // What is there now is something else than what was compared.
            RunnerEvent::Failed(failure) if failure.partly => this.compare(cx),
            RunnerEvent::Failed(_) => {}
        })
        .detach();
        Self {
            connection,
            now,
            wanted,
            server,
            by_hand: kept.by_hand,
            compared: None,
            asked: None,
            comparing: None,
            step: SharedString::default(),
            error: None,
            suggestions: Vec::new(),
            refused: HashSet::new(),
            tree,
            texts: cx.new(SideBySide::new),
            page: Page::Definitions,
            ready: None,
            writing: None,
            script: cx.new(|cx| Pane::new(window, cx)),
            back: cx.new(|cx| Pane::new(window, cx)),
            runner,
            focus: cx.focus_handle(),
        }
    }

    fn save(&self, cx: &App) -> Saved {
        let mut kept = Kept::new(
            self.now.read(cx).chosen(cx),
            self.wanted.read(cx).chosen(cx),
        );
        kept.server = self.server.value(cx).flatten();
        kept.by_hand = self.by_hand.clone();
        kept.saved()
    }

    fn title(&self, cx: &App) -> SharedString {
        let (now, wanted) = (self.now.read(cx).name(cx), self.wanted.read(cx).name(cx));
        match now.is_empty() || wanted.is_empty() {
            true => "Compare schemas".into(),
            false => format!("{now} ⇄ {wanted}").into(),
        }
    }

    fn icon(&self) -> IconName {
        IconName::GitCompare
    }

    fn closing(&self, cx: &App) -> Option<SharedString> {
        let is_running = self.runner.read(cx).is_running();
        is_running.then(|| "Its script is still running.".into())
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl SchemasPage {
    fn ask(&self, cx: &App) -> Ask {
        Ask {
            now: self.now.read(cx).chosen(cx),
            wanted: self.wanted.read(cx).chosen(cx),
            server: self.server.value(cx).flatten(),
            by_hand: self.by_hand.clone(),
            renames: Default::default(),
        }
    }

    /// Something else is chosen, so what stands there is about nothing.
    fn forget(&mut self, cx: &mut Context<Self>) {
        self.comparing = None;
        self.compared = None;
        self.asked = None;
        self.error = None;
        self.ready = None;
        self.writing = None;
        self.suggestions.clear();
        self.refused.clear();
        self.runner.update(cx, Runner::clear);
        cx.notify();
    }

    pub fn compare(&mut self, cx: &mut Context<Self>) {
        if self.runner.read(cx).is_running() {
            return;
        }
        let mut ask = self.ask(cx);
        self.error = ask.problem().map(SharedString::from);
        cx.notify();
        if self.error.is_some() {
            return;
        }
        // What was agreed on stays, as far as it is still true.
        if let (Some(compared), Some(asked)) = (&self.compared, &self.asked)
            && (&asked.now, &asked.wanted) == (&ask.now, &ask.wanted)
        {
            ask.renames = compared.diff.renames().clone();
        }
        self.step = "Connecting".into();
        self.comparing = Some(cx.spawn(async move |this, cx| {
            let asked = ask.clone();
            let page = this.clone();
            let steps = async_channel::unbounded();
            let (tell, told) = steps;
            let shown = cx.spawn(async move |cx| {
                while let Ok(step) = told.recv().await {
                    let _ = page.update(cx, |this, cx| {
                        this.step = step;
                        cx.notify();
                    });
                }
            });
            let compared = load::compare(
                ask,
                move |progress| drop(tell.try_send(SharedString::from(progress.step))),
                cx,
            )
            .await;
            drop(shown);
            let _ = this.update(cx, |this, cx| {
                this.comparing = None;
                match compared {
                    Ok(compared) => this.show(asked, compared, cx),
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            });
        }));
    }

    fn show(&mut self, asked: Ask, compared: Compared, cx: &mut Context<Self>) {
        let is_first = self.asked.is_none();
        self.asked = Some(asked);
        self.compared = Some(compared);
        let (now, wanted) = (self.now.read(cx).name(cx), self.wanted.read(cx).name(cx));
        self.texts
            .update(cx, |texts, cx| texts.set_titles(now, wanted, cx));
        self.show_items(is_first, cx);
        cx.emit(DocumentEvent::Changed);
    }

    /// `is_first` ticks what is usually wanted: all but what would be dropped.
    fn show_items(&mut self, is_first: bool, cx: &mut Context<Self>) {
        let Some(compared) = &self.compared else {
            return;
        };
        let diff = compared.diff.clone();
        let can_tick = diff.can_migrate();
        let refused = &self.refused;
        self.suggestions = diff.suggestions();
        self.suggestions
            .retain(|suggestion| !refused.contains(&key(suggestion)));
        self.tree.update(cx, |tree, cx| {
            let ticks = |item: &otterbase_core::compare::Item| {
                is_first.then_some(item.state != Difference::Extra)
            };
            tree.set_items(diff.items(), ticks, can_tick, cx);
        });
        self.write(cx);
    }

    /// Compares again with another idea of what has only a new name.
    fn rename(
        &mut self,
        change: impl FnOnce(&mut SchemaDiff) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(compared) = &self.compared else {
            return;
        };
        self.runner.update(cx, Runner::clear);
        let mut diff = (*compared.diff).clone();
        let work = cx.background_spawn(async move {
            change(&mut diff);
            Arc::new(diff)
        });
        self.writing = Some(cx.spawn(async move |this, cx| {
            let diff = work.await;
            let _ = this.update(cx, |this, cx| {
                let Some(compared) = &mut this.compared else {
                    return;
                };
                let known: HashSet<_> = compared
                    .diff
                    .items()
                    .iter()
                    .map(|item| item.object.clone())
                    .collect();
                compared.diff = diff;
                this.show_items(false, cx);
                // An object that has turned up is ticked like at first.
                this.tree.update(cx, |tree, cx| tree.tick_new(&known, cx));
            });
        }));
    }

    fn show_texts(&mut self, cx: &mut Context<Self>) {
        let object = self
            .tree
            .read(cx)
            .selected()
            .map(|item| item.object.clone());
        let diff = self.compared.as_ref().map(|compared| compared.diff.clone());
        self.texts.update(cx, |texts, cx| match (object, diff) {
            (Some(object), Some(diff)) => texts.set(move || diff.definitions(&object), cx),
            _ => texts.clear(cx),
        });
        cx.notify();
    }

    /// Writes the script for what is ticked.
    fn write(&mut self, cx: &mut Context<Self>) {
        self.ready = None;
        cx.notify();
        let Some(compared) = &self.compared else {
            return;
        };
        if !compared.diff.can_migrate() {
            self.writing = None;
            return;
        }
        let (diff, ticked) = (compared.diff.clone(), self.tree.read(cx).ticked());
        let version = compared.now.version.split(|c: char| !c.is_ascii_digit());
        let major = version.filter_map(|part| part.parse().ok()).next();
        let options = ChangeOptions {
            include: INCLUDE,
            major: major.unwrap_or(u32::MAX),
            ..ChangeOptions::default()
        };
        let work = cx.background_spawn(async move {
            let chosen = diff.choose(&ticked);
            let migration = diff.migrate(&chosen, &options);
            (chosen, migration)
        });
        self.writing = Some(cx.spawn(async move |this, cx| {
            let (chosen, migration) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.writing = None;
                let drawn_in = chosen.drawn_in.iter();
                let drawn_in: Vec<_> = drawn_in
                    .map(|(object, why)| (object.clone(), SharedString::from(why.to_string())))
                    .collect();
                this.ready = migration.map(|migration| Ready {
                    migration,
                    objects: chosen.objects.len(),
                    drawn_in: drawn_in.len(),
                });
                this.tree
                    .update(cx, |tree, cx| tree.set_drawn_in(drawn_in, cx));
                this.show_plans(cx);
                cx.notify();
            });
        }));
    }

    fn show_plans(&mut self, cx: &mut Context<Self>) {
        let ready = self.ready.as_ref().map(|ready| &ready.migration);
        let plan = Rc::new(ready.map_or(Plan::default(), |it| it.plan.clone()));
        let back = Rc::new(ready.map_or(Plan::default(), |it| it.back.clone()));
        let panes = [(self.script.clone(), plan), (self.back.clone(), back)];
        if let Some(window) = crate::shell::window(cx) {
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    for (pane, plan) in panes {
                        pane.update(cx, |pane, cx| {
                            pane.set(Ok(plan), "Tick what to change.", window, cx);
                        });
                    }
                });
            });
        }
    }

    pub fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(ready), Some(compared), Some(asked)) = (&self.ready, &self.compared, &self.asked)
        else {
            return;
        };
        let (Kind::Connection, Some(connection)) = (asked.now.kind, asked.now.connection) else {
            return;
        };
        let plan = Rc::new(ready.migration.plan.clone());
        let baseline = compared.now.what.clone().map(|what| Baseline {
            what,
            catalog: compared.now.catalog.clone(),
        });
        let (runner, shown) = (self.runner.clone(), plan.clone());
        let title = format!("Change {}?", self.now.read(cx).name(cx));
        design::review(
            title,
            "Run",
            Some(connection),
            shown,
            window,
            cx,
            move |seen, cx| {
                let work = Work {
                    connection,
                    plan: (*plan).clone(),
                    baseline: baseline.clone(),
                    seen,
                };
                runner.update(cx, |runner, cx| runner.start(work, cx));
            },
        );
    }

    fn save_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ready) = &self.ready else { return };
        let (script, back) = (
            ready.migration.plan.to_string(),
            ready.migration.back.to_string(),
        );
        let lost = ready.migration.lost.clone();
        let place = SharedString::from(self.now.read(cx).name(cx));
        let ask = AskFile {
            title: "Save the script".into(),
            name: format!("migration-{}.sql", ui::today()),
            note: "It makes the ticked differences. Nothing runs now.",
            extra: Some("Also save the way back, in a second file"),
            can_repeat: false,
            save: Rc::new(move |saving, cx| {
                let (script, back, lost) = (script.clone(), back.clone(), lost.clone());
                run::run_local(
                    "Save the script",
                    place.clone(),
                    move || Running::start(move |_| save(&saving, &script, &back, &lost)),
                    None,
                    cx,
                );
            }),
        };
        ask_file(ask, window, cx);
    }

    /// Puts the comparison on a schedule. A choice of objects can't be kept,
    /// as nobody knows what will differ then.
    fn schedule(&self, makes_changes: bool, cx: &mut App) {
        let Some(asked) = &self.asked else { return };
        let (Kind::Connection, Some(connection)) = (asked.now.kind, asked.now.connection) else {
            return;
        };
        let file = asked.wanted.file.clone().unwrap_or_default();
        let wanted = match (asked.wanted.kind, asked.wanted.connection) {
            (Kind::Connection, Some(id)) => {
                Wanted::Connection(Other::new(id, connection_name(id, cx)))
            }
            (Kind::Connection, None) => return,
            (Kind::Snapshot, _) => Wanted::Snapshot(file),
            (Kind::Script, _) => Wanted::Script(file),
        };
        let mut job = CompareSchemas::new(wanted);
        let is_all = asked.now.schema.is_none() && asked.wanted.schema.is_none();
        if let Some(compared) = &self.compared
            && (!is_all || !asked.by_hand.is_empty())
        {
            job.schemas = compared.pairs.clone();
        }
        if makes_changes {
            job.then = Then::Run;
        }
        schedule::add(connection, Job::CompareSchemas(job), cx);
    }

    fn swap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (now, wanted) = (
            self.now.read(cx).chosen(cx),
            self.wanted.read(cx).chosen(cx),
        );
        self.now.update(cx, |side, cx| side.set(wanted, window, cx));
        self.wanted.update(cx, |side, cx| side.set(now, window, cx));
    }

    /// Lets the user say which schemas belong together.
    fn pair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(compared) = &self.compared else {
            return;
        };
        let (mine, theirs) = (
            names(&compared.now.catalog),
            names(&compared.wanted.catalog),
        );
        let pairs: &[SchemaPair] = &compared.pairs;
        let mut rows = Vec::new();
        for name in mine {
            let options = std::iter::once((None, SharedString::from("Not compared")));
            let theirs = theirs.iter();
            let options = options.chain(theirs.map(|t| (Some(t.clone()), t.clone().into())));
            let choice = Choice::new(options, window, cx);
            let pair = pairs.iter().find(|pair| pair.now.as_ref() == Some(&name));
            choice.select(pair.and_then(|pair| pair.wanted.clone()), window, cx);
            rows.push((name, choice));
        }
        let rows = Rc::new(rows);
        let page = cx.weak_entity();
        ui::open_dialog(window, cx, move |dialog, _, _| {
            let (done, page) = (rows.clone(), page.clone());
            let lines = rows.iter().map(|(name, choice)| {
                h_flex()
                    .gap(size(12.))
                    .body()
                    .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                    .child("is like")
                    .child(
                        div()
                            .w(size(240.))
                            .child(choice.field("Schema of the other side")),
                    )
            });
            dialog
                .title("Pair schemas")
                .w(px(560.))
                .child(
                    v_flex()
                        .id("pairs")
                        .max_h(px(400.))
                        .overflow_y_scroll()
                        .gap(size(8.))
                        .children(lines),
                )
                .footer(ui::dialog_footer("Compare"))
                .on_ok(move |_, _, cx| {
                    let pairs = done
                        .iter()
                        .map(|(name, choice)| (name.clone(), choice.value(cx).flatten()));
                    let pairs: Vec<_> = pairs.collect();
                    let _ = page.update(cx, |this, cx| {
                        this.by_hand = pairs;
                        cx.emit(DocumentEvent::Changed);
                        this.compare(cx);
                    });
                    true
                })
        });
        ui::hold_focus(window, cx);
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_busy = self.comparing.is_some();
        let is_running = self.runner.read(cx).is_running();
        let wants_server = self.ask(cx).wants_server();
        let below = wants_server.then(|| {
            h_flex()
                .gap(size(8.))
                .body()
                .text_color(cx.look().quiet)
                .child("Try it on")
                .child(
                    div()
                        .w(size(260.))
                        .text_color(cx.look().text)
                        .child(self.server.field("Try the script on")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .small_text()
                        .child("In a database that is made and dropped again."),
                )
        });
        let swap = ui::icon_button("swap", IconName::ArrowLeftRight, "Swap both sides", cx)
            .text_color(cx.look().text)
            .disabled(is_busy || is_running)
            .on_click(cx.listener(|this, _, window, cx| this.swap(window, cx)));
        let problem = self.ask(cx).problem();
        let action = match (is_busy, self.compared.is_some()) {
            (true, _) => {
                ui::plain_button("stop", "Stop").on_click(cx.listener(|this, _, _, cx| {
                    this.comparing = None;
                    cx.notify();
                }))
            }
            (false, has_result) => match has_result {
                true => ui::plain_button("compare", "Compare again").icon(IconName::RefreshCw),
                false => ui::primary_button("compare", "Compare"),
            }
            .disabled(is_running || problem.is_some())
            .when_some(problem, |button, problem| button.tooltip(problem))
            .on_click(cx.listener(|this, _, _, cx| {
                this.runner.update(cx, Runner::clear);
                this.compare(cx);
            })),
        };
        sides_card([&self.now, &self.wanted], swap, action, below, cx)
    }

    fn suggestion_row(
        &self,
        ix: usize,
        suggestion: &Suggestion,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (what, to) = match &suggestion.column {
            Some((from, to)) => (
                format!("Column {from} of {}", suggestion.to.name),
                to.clone(),
            ),
            None => (
                format!(
                    "The {} {}",
                    suggestion.object.kind.label(),
                    suggestion.object.name.name
                ),
                suggestion.to.name.clone(),
            ),
        };
        let text = format!(
            "{what} could be {to} under its old name ({} % alike). If so, it is renamed.",
            suggestion.likeness
        );
        let (yes, no) = (suggestion.clone(), key(suggestion));
        ui::note(NoteKind::Info, text, cx)
            .items_center()
            .py(size(6.))
            .child(
                ui::plain_button(("same", ix), "It is the same").on_click(cx.listener(
                    move |this, _, _, cx| {
                        let yes = yes.clone();
                        this.rename(move |diff| diff.accept(&yes), cx);
                    },
                )),
            )
            .child(ui::ghost_button(("other", ix), "No").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.refused.insert(no.clone());
                    this.suggestions.retain(|s| key(s) != no);
                    cx.notify();
                },
            )))
    }

    fn suggestions(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.suggestions.is_empty() || self.compared.is_none() {
            return None;
        }
        let shown = self.suggestions.iter().take(SUGGESTIONS).enumerate();
        let shown: Vec<_> = shown
            .map(|(ix, suggestion)| self.suggestion_row(ix, suggestion, cx))
            .collect();
        let more = self.suggestions.len().saturating_sub(SUGGESTIONS);
        Some(
            v_flex()
                .flex_shrink_0()
                .gap(size(6.))
                .children(shown)
                .when(more > 0, |rows| {
                    rows.child(
                        div()
                            .px(size(12.))
                            .small_text()
                            .text_color(cx.look().quiet)
                            .child(format!("{more} more")),
                    )
                }),
        )
    }

    fn details(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let can_migrate = (self.compared.as_ref()).is_some_and(|it| it.diff.can_migrate());
        let mut pages = vec![(Page::Definitions, "Definitions")];
        if can_migrate {
            pages.extend([(Page::Script, "Script"), (Page::Back, "Way back")]);
        }
        let page = if can_migrate {
            self.page
        } else {
            Page::Definitions
        };
        let look = *cx.look();
        let chosen = pages.iter().position(|(other, _)| *other == page);
        let titles: Vec<_> = pages.iter().map(|(_, title)| *title).collect();
        let this = cx.weak_entity();
        let tabs = ui::segments("details", titles, chosen, move |ix, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.page = pages[ix].0;
                cx.notify();
            });
        });
        let lost = self.ready.iter().flat_map(|ready| &ready.migration.lost);
        let lost: Vec<_> = lost.map(|line| line.to_string()).collect();
        let notes = self.tree.read(cx).selected().map(|item| item.notes.clone());
        let notes = notes.filter(|notes| !notes.is_empty() && page == Page::Definitions);
        let notes = notes.map(|notes| {
            let notes: Vec<_> = notes.iter().map(|note| note.to_string()).collect();
            ui::note(NoteKind::Info, notes.join("\n"), cx)
        });
        let body = match page {
            Page::Definitions => self.texts.clone().into_any_element(),
            Page::Script => self.script.clone().into_any_element(),
            Page::Back => self.back.clone().into_any_element(),
        };
        // One can lose a lot, and the script has to stay in view.
        let lost = (page == Page::Back).then(|| {
            let note = match lost.is_empty() {
                true => ui::note(
                    NoteKind::Info,
                    "This takes the script back, once it has run.",
                    cx,
                ),
                false => {
                    let first = "This takes the script back, once it has run. It can't bring back:";
                    let text = format!("{first}\n{}", lost.join("\n"));
                    ui::note(NoteKind::Warning, text, cx)
                }
            };
            div()
                .id("lost")
                .flex_shrink_0()
                .max_h(size(140.))
                .overflow_y_scroll()
                .child(note)
        });
        v_flex()
            .size_full()
            .pl(size(8.))
            .pr(size(12.))
            .pb(size(10.))
            .gap(size(8.))
            .child(h_flex().flex_shrink_0().child(tabs))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .rounded(size(14.))
                    .overflow_hidden()
                    .bg(look.field)
                    .child(body),
            )
            .children(notes)
            .children(lost)
            .children(self.suggestions(cx))
    }

    fn footer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_running = self.runner.read(cx).is_running();
        let can_migrate = (self.compared.as_ref()).is_some_and(|it| it.diff.can_migrate());
        let steps = self
            .ready
            .as_ref()
            .map_or(0, |ready| ready.migration.plan.steps.len());
        let (text, detail) = match (&self.ready, &self.writing) {
            _ if !can_migrate => (
                "Only compared".to_owned(),
                "The two servers write definitions differently.".to_owned(),
            ),
            (_, Some(_)) => ("Writing the script…".to_owned(), String::new()),
            (Some(ready), _) if ready.objects > 0 => {
                let own = ready.objects - ready.drawn_in;
                let mut text = format!("{} to change", ui::count(own, "object", "objects"));
                if ready.drawn_in > 0 {
                    text += &format!(", and {} that they need", ui::grouped(ready.drawn_in));
                }
                (text, ui::count(steps, "statement", "statements"))
            }
            _ => ("Nothing is ticked".to_owned(), String::new()),
        };
        let asked = self.asked.as_ref();
        let on_server = asked.is_some_and(|asked| asked.now.kind == Kind::Connection);
        let is_ready = steps > 0 && self.writing.is_none() && !is_running;
        let environment = self.connection.and_then(|id| {
            let connections = State::global(cx).connections.read(cx);
            connections.profile(id).map(|profile| profile.environment)
        });
        let run = match self.connection {
            Some(id) => format!("Run on {}…", connection_name(id, cx)),
            None => "Run…".to_owned(),
        };
        let run = match environment {
            Some(Environment::Production) => ui::danger_button("run", run),
            _ => ui::primary_button("run", run),
        };
        let page = cx.weak_entity();
        let runner = self.runner.read(cx);
        let news = (runner.is_running() || runner.error().is_some())
            .then(|| div().px(size(12.)).pb(size(8.)).child(self.runner.clone()));
        let schedule = ui::ghost_button("schedule", "Schedule…")
            .icon(IconName::Clock)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, window, cx| {
                let entry = |title: &'static str, makes_changes: bool| {
                    let page = page.clone();
                    Entry::new(title, "job", move |_, cx| {
                        let _ = page.update(cx, |this, cx| this.schedule(makes_changes, cx));
                    })
                };
                let mut entries = vec![entry("Look for differences", false)];
                if can_migrate {
                    entries.push(entry("Add and change what differs", true));
                }
                ui::menus::fill(menu, entries, window, cx)
            });
        v_flex().flex_shrink_0().children(news).child(
            bottom_bar(cx)
                .child(div().flex_shrink_0().title_font().child(text))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(cx.look().quiet)
                        .child(detail),
                )
                .when(on_server, |row| row.child(schedule))
                .when(can_migrate, |row| {
                    row.child(
                        ui::plain_button("save-script", "Save script…")
                            .disabled(!is_ready)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save_script(window, cx)),
                            ),
                    )
                })
                .when(can_migrate && on_server, |row| {
                    row.child(
                        run.disabled(!is_ready)
                            .on_click(cx.listener(|this, _, window, cx| this.run(window, cx))),
                    )
                }),
        )
    }
}

fn key(suggestion: &Suggestion) -> (ObjectRef, String) {
    let to = match &suggestion.column {
        Some((from, to)) => format!("{from} {to}"),
        None => suggestion.to.to_string(),
    };
    (suggestion.object.clone(), to)
}

/// Writes the script, and the way back next to it if that is wanted.
fn save(
    saving: &Saving,
    script: &str,
    back: &str,
    lost: &[String],
) -> Result<Report, otterbase_core::transfer::JobError> {
    let mut report = Report::default();
    let write = |path: &std::path::Path, text: &str| {
        let target = Target::File(path.to_owned());
        let mut output = Output::create(&target, saving.if_exists, Compression::of(path))?;
        output.write(format!("{text}\n").as_bytes())?;
        output.commit()
    };
    // The second one first: a script alone would look as if all had worked.
    if saving.extra {
        let name = saving.path.file_name().unwrap_or_default();
        let name = name.to_string_lossy();
        let (stem, end) = name.split_once('.').unwrap_or((&name, "sql"));
        let path = saving.path.with_file_name(format!("{stem}-back.{end}"));
        let lost = lost.iter().flat_map(|line| line.lines());
        let lost: String = lost
            .map(|line| format!("-- Not brought back: {line}\n"))
            .collect();
        write(&path, &format!("{lost}{back}"))?;
        report.files.push(path);
    }
    write(&saving.path, script)?;
    report.files.push(saving.path.clone());
    let files = report.files.iter().map(|path| path.display().to_string());
    report.summary = format!("Saved to {}", files.collect::<Vec<_>>().join(" and "));
    Ok(report)
}

impl Focusable for SchemasPage {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.compared.is_some() {
            true => self.tree.focus_handle(cx),
            false => self.focus.clone(),
        }
    }
}

impl Render for SchemasPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = v_flex()
            .size_full()
            .key_context("Compare")
            .track_focus(&self.focus)
            .child(self.header(cx))
            .children(self.error.clone().map(|e| ui::banner(e, true, cx)));
        let step = || {
            h_flex()
                .flex_shrink_0()
                .px(size(24.))
                .pb(size(8.))
                .gap(size(8.))
                .body()
                .text_color(cx.look().quiet)
                .child(Spinner::new().small())
                .child(self.step.clone())
        };
        let Some(compared) = &self.compared else {
            return page.child(match self.comparing.is_some() {
                true => v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .child(step())
                    .into_any_element(),
                false => div()
                    .flex_1()
                    .min_h_0()
                    .child(ui::empty(
                        Scene::Peek,
                        "What is different?",
                        "Compares tables, views, routines, and the rest of two databases, and \
                         writes the script that makes the first like the second. Nothing changes \
                         until you run it.",
                    ))
                    .into_any_element(),
            });
        };
        let can_pair = self
            .asked
            .as_ref()
            .is_some_and(|asked| asked.now.schema.is_none() && asked.wanted.schema.is_none())
            && !compared.now.catalog.schemas.is_empty();
        let notes = compared.notes.clone();
        page.children(notes.into_iter().map(|note| ui::banner(note, false, cx)))
            .children(self.comparing.is_some().then(step))
            .child(
                div().flex_1().min_h_0().child(
                    ui::h_resizable("compare-panels")
                        .child(
                            resizable_panel().size(px(340.)).child(
                                v_flex()
                                    .size_full()
                                    .pl(size(12.))
                                    .pb(size(8.))
                                    .child(div().flex_1().min_h_0().child(self.tree.clone()))
                                    .when(can_pair, |tree| {
                                        tree.child(h_flex().flex_shrink_0().pt(size(6.)).child(
                                            ui::ghost_button("pair", "Pair schemas…").on_click(
                                                cx.listener(|this, _, window, cx| {
                                                    this.pair(window, cx)
                                                }),
                                            ),
                                        ))
                                    }),
                            ),
                        )
                        .child(resizable_panel().child(self.details(cx))),
                ),
            )
            .child(self.footer(cx))
    }
}

#[cfg(test)]
impl SchemasPage {
    /// Whether there is a script for all that is ticked.
    pub fn is_written(&self) -> bool {
        self.comparing.is_none() && self.writing.is_none() && self.compared.is_some()
    }

    pub fn failure(&self, cx: &App) -> Option<SharedString> {
        self.runner.read(cx).error().cloned()
    }

    /// The names of what may have been renamed.
    pub fn suggested(&self) -> Vec<&str> {
        let suggestions = self.suggestions.iter();
        suggestions.map(|s| &*s.object.name.name).collect()
    }

    pub fn accept_first(&mut self, cx: &mut Context<Self>) {
        let first = self.suggestions[0].clone();
        self.rename(move |diff| diff.accept(&first), cx);
    }

    /// Everything that differs.
    pub fn left(&self) -> Vec<ObjectRef> {
        let items = self.compared.iter().flat_map(|it| it.diff.items());
        let items = items.filter(|item| item.state != Difference::Same);
        items.map(|item| item.object.clone()).collect()
    }
}
