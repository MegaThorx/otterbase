//! One popup to find things by a few letters: any object in an open database,
//! or a command to run.

mod commands;
mod names;
#[cfg(test)]
mod tests;

use std::ops::Range;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, IndexPath, Sizable as _, WindowExt as _,
        command::{Command as Palette, CommandGroup, CommandItem, CommandState},
        h_flex,
        kbd::Kbd,
        tab::{Tab, TabBar},
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::{KindFilter, NameQuery, ObjectRef};
use uuid::Uuid;

use crate::{
    features::{object, object_tree},
    registry::{Command, Menu, Registry, TreeNode, commands::shortcut},
    state::State,
};
use commands::{Action, Entry};
use names::Hit;
pub use names::Names;

const LIMIT: usize = 100;

const KINDS: [(KindFilter, &str); 5] = [
    (KindFilter::All, "All"),
    (KindFilter::Relations, "Tables"),
    (KindFilter::Columns, "Columns"),
    (KindFilter::Routines, "Functions"),
    (KindFilter::Others, "Other"),
];

pub fn register(registry: &mut Registry) {
    registry.command(
        Command::new("finder.objects", "Go to object…", |window, cx| {
            open(Mode::Objects, window, cx);
        })
        .menu(Menu::View, "0 find")
        .shortcut("secondary-p"),
    );
    registry.command(
        Command::new("finder.commands", "Run a command…", |window, cx| {
            open(Mode::Commands, window, cx);
        })
        .menu(Menu::View, "0 find")
        .shortcut("secondary-shift-p"),
    );
    registry.on_start(|_, cx| commands::load(cx));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Objects,
    Commands,
}

/// The popup that is open, so that a second one doesn't come on top.
#[derive(Default)]
struct Current(Option<WeakEntity<Finder>>);

impl Global for Current {}

struct Finder {
    mode: Mode,
    state: Entity<CommandState>,
    names: Entity<Names>,
    kinds: KindFilter,
    query: SharedString,
    hits: Vec<Hit>,
    /// Everything that can be run, and what of it matches.
    commands: Vec<Entry>,
    shown: Vec<Entry>,
    searching: Option<Task<()>>,
    /// Enter was pressed before the search was done.
    confirm: Option<Open>,
    _subscriptions: [Subscription; 2],
}

/// What to do with what was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Open {
    Content,
    InTree,
}

fn current(cx: &App) -> Option<Entity<Finder>> {
    cx.try_global::<Current>()?.0.as_ref()?.upgrade()
}

fn open(mode: Mode, window: &mut Window, cx: &mut App) {
    // The other mode takes the place of this one.
    if current(cx).is_some() {
        window.close_dialog(cx);
    }
    // Which object is the current one depends on what has the focus now.
    let node = object::current(window, cx);
    let finder = cx.new(|cx| Finder::new(mode, node, window, cx));
    cx.set_global(Current(Some(finder.downgrade())));
    let state = finder.read(cx).state.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        dialog
            .p_0()
            .w(px(640.))
            .margin_top(px(80.))
            .close_button(false)
            .child(finder.clone())
    });
    window.defer(cx, move |window, cx| {
        state.update(cx, |state, cx| state.focus(window, cx));
    });
}

impl Finder {
    fn new(
        mode: Mode,
        node: Option<TreeNode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let names = Names::global(cx);
        if mode == Mode::Objects {
            names.update(cx, Names::want_all);
        }
        let changes = cx.observe_in(&names, window, |this, _, window, cx| {
            this.search(window, cx);
        });
        let this = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let _ = this.update(cx, |this, cx| this.on_key(&event.keystroke, window, cx));
        });
        let commands = match mode {
            Mode::Commands => commands::all(node.as_ref(), cx),
            Mode::Objects => Vec::new(),
        };
        Self {
            mode,
            state: cx.new(|cx| CommandState::new(window, cx)),
            names,
            kinds: KindFilter::All,
            query: SharedString::default(),
            hits: Vec::new(),
            shown: commands.clone(),
            commands,
            searching: None,
            confirm: None,
            _subscriptions: [changes, keys],
        }
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Commands {
            self.shown = commands::filter(&self.commands, &self.query);
            return cx.notify();
        }
        let query = NameQuery::new(&self.query);
        let names = self.names.read(cx);
        let hits = names.search(query, self.kinds, LIMIT, cx);
        self.searching = Some(cx.spawn_in(window, async move |this, cx| {
            let hits = hits.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.hits = hits;
                this.searching = None;
                cx.notify();
                if let Some(how) = this.confirm.take() {
                    this.open(0, how, window, cx);
                }
            });
        }));
        cx.notify();
    }

    fn set_kinds(&mut self, kinds: KindFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.kinds = kinds;
        self.search(window, cx);
    }

    /// The position in one flat list, over all groups.
    fn position(&self, path: IndexPath) -> usize {
        match self.mode {
            Mode::Objects => path.row,
            Mode::Commands => {
                let groups = groups(&self.shown);
                groups.get(path.section).map_or(0, |group| group.start) + path.row
            }
        }
    }

    fn confirm(&mut self, ix: usize, how: Open, window: &mut Window, cx: &mut Context<Self>) {
        match self.searching {
            Some(_) => self.confirm = Some(how),
            None => self.open(ix, how, window, cx),
        }
    }

    fn open(&mut self, ix: usize, how: Open, window: &mut Window, cx: &mut Context<Self>) {
        // The dialog gives the focus back first, as commands may depend on it.
        match self.mode {
            Mode::Commands => {
                let Some(entry) = self.shown.get(ix) else {
                    return;
                };
                let action = entry.action.clone();
                window.close_dialog(cx);
                window.defer(cx, move |window, cx| commands::run(&action, window, cx));
            }
            Mode::Objects => {
                let Some(hit) = self.hits.get(ix) else {
                    return;
                };
                let (connection, object) = (hit.connection, hit.found.object.clone());
                window.close_dialog(cx);
                window.defer(cx, move |window, cx| match how {
                    Open::InTree => object_tree::reveal(connection, object, window, cx),
                    Open::Content => {
                        let node = TreeNode::Object { connection, object };
                        if !object_tree::activate(&node, window, cx)
                            && let TreeNode::Object { connection, object } = node
                        {
                            object_tree::reveal(connection, object, window, cx);
                        }
                    }
                });
            }
        }
    }

    /// Comes before all shortcuts, which would otherwise work on what is
    /// behind the popup.
    fn on_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        match (self.mode, key.key.as_str()) {
            (Mode::Objects, "tab") => {
                let at = KINDS.iter().position(|(kinds, _)| *kinds == self.kinds);
                let step = if key.modifiers.shift {
                    KINDS.len() - 1
                } else {
                    1
                };
                let next = (at.unwrap_or(0) + step) % KINDS.len();
                self.set_kinds(KINDS[next].0, window, cx);
            }
            (Mode::Objects, "enter") if key.modifiers.secondary(cx) => {
                let selected = self.state.read(cx).selected_index();
                let ix = selected.map_or(0, |path| path.row);
                self.confirm(ix, Open::InTree, window, cx);
            }
            // Not only the text goes, as it would by itself.
            (_, "escape") => window.close_dialog(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn objects(&self, palette: Palette, cx: &App) -> Palette {
        let several = {
            let mut ids = self.hits.iter().map(|hit| hit.connection);
            let first = ids.next();
            ids.any(|id| Some(id) != first)
        };
        let items = self.hits.iter().map(|hit| {
            let object = &hit.found.object;
            let place = place(object, several.then_some(hit.connection), cx);
            item(
                object_tree::icon_of(object.kind),
                object.short_name().to_owned().into(),
                hit.found.matched.clone(),
                place.into(),
                None,
            )
        });
        let message = if self.query.trim().is_empty() {
            match self.names.read(cx).len() {
                0 if !self.names.read(cx).is_reading(cx) => "No connection is open.",
                _ => "Type a few letters of a name, such as cust, shop.cust, or cust mail.",
            }
        } else if self.searching.is_some() || self.names.read(cx).is_reading(cx) {
            "Searching…"
        } else {
            "Nothing has this name."
        };
        palette
            .items(items)
            .empty(move |_, _, cx| hint(message, cx))
            .placeholder("Name of a table, column, function, …")
    }

    fn commands(&self, mut palette: Palette, cx: &App) -> Palette {
        for range in groups(&self.shown) {
            let entries = &self.shown[range];
            let items = entries.iter().map(|entry| {
                let (icon, keys) = match &entry.action {
                    Action::Command(command) => (IconName::ChevronRight, shortcut(command.id, cx)),
                    Action::Object(_, TreeNode::Object { object, .. }) => {
                        (object_tree::icon_of(object.kind), None)
                    }
                    Action::Object(_, TreeNode::Connection(_)) => (IconName::Database, None),
                    Action::Object(_, TreeNode::Folder(_)) => (IconName::Folder, None),
                };
                let (title, matched) = (entry.title.clone(), entry.matched.clone());
                item(icon, title, matched, SharedString::default(), keys)
            });
            let group = CommandGroup::new().items(items);
            palette = palette.group(match entries[0].heading {
                "" => group,
                heading => group.label(heading),
            });
        }
        palette
            .empty(|_, _, cx| hint("There is no such command.", cx))
            .placeholder("What do you want to do?")
    }
}

/// Entries with the same heading follow each other.
fn groups(entries: &[Entry]) -> Vec<Range<usize>> {
    let mut groups: Vec<Range<usize>> = Vec::new();
    for (ix, entry) in entries.iter().enumerate() {
        match groups.last_mut() {
            Some(last) if entries[last.start].heading == entry.heading => last.end = ix + 1,
            _ => groups.push(ix..ix + 1),
        }
    }
    groups
}

/// What kind of object it is, and where.
fn place(object: &ObjectRef, connection: Option<Uuid>, cx: &App) -> String {
    let mut place = object.kind.label().to_owned();
    if object.kind.is_part() {
        place += &format!(" of {}", object.name);
    } else if object.kind.is_in_schema() {
        if let Some(signature) = &object.detail {
            place += &format!(" ({signature})");
        }
        place += &format!(" in {}", object.name.schema);
    }
    if let Some(connection) = connection {
        let connections = State::global(cx).connections.read(cx);
        if let Some(profile) = connections.profile(connection) {
            place += &format!(" · {}", profile.name);
        }
    }
    place
}

fn hint(text: &'static str, cx: &App) -> impl IntoElement + use<> {
    div()
        .p_4()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

fn item(
    icon: IconName,
    title: SharedString,
    matched: Vec<Range<usize>>,
    detail: SharedString,
    keys: Option<Keystroke>,
) -> CommandItem {
    CommandItem::new().label(title.clone()).child(move |_, cx| {
        let theme = cx.theme();
        let found = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            color: Some(theme.link),
            ..HighlightStyle::default()
        };
        let matched = matched.iter().map(|range| (range.clone(), found));
        let mut place = div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_right()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(detail.clone());
        place.style().flex_shrink = Some(1000.);
        h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .text_sm()
            .child(Icon::new(icon).xsmall().text_color(theme.muted_foreground))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(StyledText::new(title.clone()).with_highlights(matched)),
            )
            .child(place)
            .children(keys.clone().map(Kbd::new))
    })
}

impl Render for Finder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let (queried, confirmed) = (this.clone(), this);
        let palette = Palette::new(&self.state)
            .filterable(false)
            .bordered(false)
            .max_h(px(420.))
            .on_query(move |query, window, cx| {
                let query = query.to_owned().into();
                let _ = queried.update(cx, |this, cx| {
                    this.query = query;
                    this.search(window, cx);
                });
            })
            .on_confirm(move |path, window, cx| {
                let _ = confirmed.update(cx, |this, cx| {
                    let ix = this.position(path);
                    this.confirm(ix, Open::Content, window, cx);
                });
            })
            .on_cancel(|window, cx| window.close_dialog(cx));
        let palette = match self.mode {
            Mode::Objects => self.objects(palette, cx),
            Mode::Commands => self.commands(palette, cx),
        };
        let kinds = (self.mode == Mode::Objects).then(|| {
            let selected = KINDS.iter().position(|(kinds, _)| *kinds == self.kinds);
            let tabs = KINDS.iter().map(|(_, title)| Tab::new().label(*title));
            h_flex()
                .px_2()
                .py_1p5()
                .gap_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    TabBar::new("kinds")
                        .segmented()
                        .xsmall()
                        .selected_index(selected.unwrap_or(0))
                        .children(tabs)
                        .on_click(cx.listener(|this, ix: &usize, window, cx| {
                            this.set_kinds(KINDS[*ix].0, window, cx);
                        })),
                )
                .child(div().flex_1())
                .child(match cfg!(target_os = "macos") {
                    true => "Tab changes the kind. Cmd+Enter shows it in the tree.",
                    false => "Tab changes the kind. Ctrl+Enter shows it in the tree.",
                })
        });
        div().child(palette).children(kinds)
    }
}
