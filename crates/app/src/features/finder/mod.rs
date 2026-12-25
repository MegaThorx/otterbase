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
        Icon, WindowExt as _, h_flex,
        input::{InputEvent, InputState},
        kbd::Kbd,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::catalog::{KindFilter, NameQuery, ObjectRef};
use otterbase_store::Snippet;
use uuid::Uuid;

use crate::{
    features::{object, object_tree, snippets},
    registry::{Command, Menu, Registry, TreeNode, commands::shortcut},
    state::State,
    ui::{self, ActiveLook as _, Letters as _, Scene, size},
};
use commands::{Action, Entry};
use names::Hit;
pub use names::Names;

const LIMIT: usize = 100;
/// How many objects come before the commands when both are searched.
const FEW: usize = 12;
/// Rows to move by with Page Up and Page Down.
const PAGE: usize = 8;

/// What to look for, in the order of the choice below the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Everything,
    Objects(KindFilter),
    Commands,
}

const KINDS: [(Kind, &str); 6] = [
    (Kind::Everything, "Everything"),
    (Kind::Objects(KindFilter::Relations), "Tables"),
    (Kind::Objects(KindFilter::Columns), "Columns"),
    (Kind::Objects(KindFilter::Routines), "Functions"),
    (Kind::Objects(KindFilter::Others), "Other"),
    (Kind::Commands, "Commands"),
];

pub fn register(registry: &mut Registry) {
    registry.command(
        Command::new("finder.objects", "Go to object…", |window, cx| {
            open(Kind::Everything, window, cx);
        })
        .menu(Menu::View, "0 find")
        .shortcut("secondary-p"),
    );
    registry.command(
        Command::new("finder.commands", "Run a command…", |window, cx| {
            open(Kind::Commands, window, cx);
        })
        .menu(Menu::View, "0 find")
        .shortcut("secondary-shift-p"),
    );
    registry.on_start(|_, cx| commands::load(cx));
}

/// The popup that is open, so that a second one doesn't come on top.
#[derive(Default)]
struct Current(Option<WeakEntity<Finder>>);

impl Global for Current {}

struct Finder {
    kind: Kind,
    input: Entity<InputState>,
    names: Entity<Names>,
    hits: Vec<Hit>,
    /// Saved queries that match.
    saved: Vec<Snippet>,
    /// Everything that can be run, and what of it matches.
    commands: Vec<Entry>,
    shown: Vec<Entry>,
    /// What stands in the list, headings included.
    lines: Vec<Line>,
    list: ListState,
    /// Whether a command fits better than any object, see [`Self::source`].
    commands_first: bool,
    /// The chosen one, as they stand in the list.
    at: usize,
    searching: Option<Task<()>>,
    /// Enter was pressed before the search was done.
    confirm: Option<Open>,
    /// The popup takes a moment to go, and keys are for what is behind it then.
    is_done: bool,
    _subscriptions: [Subscription; 3],
}

#[derive(Clone, Copy)]
enum Line {
    Heading(&'static str),
    Item(usize),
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

fn open(kind: Kind, window: &mut Window, cx: &mut App) {
    // The other one takes the place of this one.
    if current(cx).is_some() {
        window.close_dialog(cx);
    }
    // Which object is the current one depends on what has the focus now.
    let node = object::current(window, cx);
    let finder = cx.new(|cx| Finder::new(kind, node, window, cx));
    cx.set_global(Current(Some(finder.downgrade())));
    let input = finder.read(cx).input.clone();
    ui::open_dialog(window, cx, move |dialog, _, _| {
        dialog
            .p_0()
            .w(px(640.))
            .margin_top(px(96.))
            .rounded(size(22.))
            .close_button(false)
            .child(finder.clone())
    });
    window.defer(cx, move |window, cx| {
        input.update(cx, |input, cx| input.focus(window, cx));
    });
}

impl Finder {
    fn new(
        kind: Kind,
        node: Option<TreeNode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let names = Names::global(cx);
        if kind != Kind::Commands {
            names.update(cx, Names::want_all);
        }
        let changes = cx.observe_in(&names, window, |this, _, window, cx| {
            this.search(window, cx);
        });
        let this = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let _ = this.update(cx, |this, cx| this.on_key(&event.keystroke, window, cx));
        });
        let hint = "Name of a table, column, function, or command";
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let typed = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.at = 0;
                this.search(window, cx);
            }
        });
        let commands = commands::all(node.as_ref(), cx);
        let mut this = Self {
            kind,
            input,
            names,
            hits: Vec::new(),
            commands_first: false,
            saved: Vec::new(),
            shown: commands.clone(),
            commands,
            lines: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            at: 0,
            searching: None,
            confirm: None,
            is_done: false,
            _subscriptions: [changes, keys, typed],
        };
        this.build();
        this
    }

    fn query(&self, cx: &App) -> SharedString {
        self.input.read(cx).value()
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.query(cx);
        self.shown = match self.kind {
            Kind::Objects(_) => Vec::new(),
            _ => commands::filter(&self.commands, &text),
        };
        self.saved = match self.kind {
            Kind::Everything => snippets::named(&text, cx),
            _ => Vec::new(),
        };
        let (kinds, limit) = match self.kind {
            Kind::Commands => {
                self.hits = Vec::new();
                self.searching = None;
                self.build();
                return cx.notify();
            }
            Kind::Objects(kinds) => (kinds, LIMIT),
            Kind::Everything if self.shown.is_empty() => (KindFilter::All, LIMIT),
            Kind::Everything => (KindFilter::All, FEW),
        };
        let names = self.names.read(cx);
        let hits = names.search(NameQuery::new(&text), kinds, limit, cx);
        self.searching = Some(cx.spawn_in(window, async move |this, cx| {
            let hits = hits.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.hits = hits;
                this.searching = None;
                this.build();
                cx.notify();
                if let Some(how) = this.confirm.take() {
                    this.open(0, how, window, cx);
                }
            });
        }));
        self.build();
        cx.notify();
    }

    /// Puts headings between what was found.
    fn build(&mut self) {
        let mut lines = Vec::new();
        let mut ix = 0;
        let mut part = |heading: &'static str, count: usize| {
            if count > 0 && !heading.is_empty() {
                lines.push(Line::Heading(heading));
            }
            lines.extend((ix..ix + count).map(Line::Item));
            ix += count;
        };
        let command = self.shown.first();
        let command = command.filter(|entry| entry.elsewhere.is_none());
        let object = self.hits.first().map(|hit| hit.found.score);
        self.commands_first = command.is_some_and(|entry| object.is_some_and(|it| entry.fit > it));
        if !self.commands_first {
            part("Objects", self.hits.len());
            part("Saved queries", self.saved.len());
        }
        for range in groups(&self.shown) {
            let heading = match self.shown[range.start].heading {
                "" if self.kind == Kind::Everything => "Commands",
                heading => heading,
            };
            part(heading, range.len());
        }
        if self.commands_first {
            part("Objects", self.hits.len());
            part("Saved queries", self.saved.len());
        }
        self.at = self.at.min(ix.saturating_sub(1));
        self.list.reset(lines.len());
        self.lines = lines;
        self.reveal();
    }

    /// Where something in the list comes from, counted over hits, saved queries,
    /// and commands.
    fn source(&self, ix: usize) -> usize {
        let others = self.hits.len() + self.saved.len();
        match self.commands_first {
            true if ix < self.shown.len() => ix + others,
            true => ix - self.shown.len(),
            false => ix,
        }
    }

    fn count(&self) -> usize {
        self.hits.len() + self.saved.len() + self.shown.len()
    }

    fn reveal(&self) {
        let mut lines = self.lines.iter();
        let line = lines.position(|line| matches!(line, Line::Item(ix) if *ix == self.at));
        if let Some(line) = line {
            // The heading above the first one comes along.
            self.list
                .scroll_to_reveal_item(if self.at == 0 { 0 } else { line });
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.count();
        if count == 0 {
            return;
        }
        // One step goes around, many stop at the end.
        self.at = match by.abs() {
            1 => (self.at + count).saturating_add_signed(by) % count,
            _ => self.at.saturating_add_signed(by).min(count - 1),
        };
        self.reveal();
        cx.notify();
    }

    fn set_kind(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        if kind != Kind::Commands {
            self.names.update(cx, Names::want_all);
        }
        self.kind = kind;
        self.at = 0;
        self.search(window, cx);
    }

    fn confirm(&mut self, ix: usize, how: Open, window: &mut Window, cx: &mut Context<Self>) {
        match self.searching {
            Some(_) => self.confirm = Some(how),
            None => self.open(ix, how, window, cx),
        }
    }

    fn open(&mut self, ix: usize, how: Open, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.source(ix);
        // The dialog gives the focus back first, as commands may depend on it.
        if let Some(hit) = self.hits.get(ix) {
            let (connection, object) = (hit.connection, hit.found.object.clone());
            self.close(window, cx);
            return window.defer(cx, move |window, cx| match how {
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
        let ix = ix - self.hits.len();
        if let Some(saved) = self.saved.get(ix).cloned() {
            self.close(window, cx);
            return window.defer(cx, move |window, cx| snippets::open(&saved, window, cx));
        }
        let entry = self.shown.get(ix - self.saved.len());
        // What works elsewhere only says where.
        let Some(entry) = entry.filter(|entry| entry.elsewhere.is_none()) else {
            return;
        };
        let action = entry.action.clone();
        self.close(window, cx);
        window.defer(cx, move |window, cx| commands::run(&action, window, cx));
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_done = true;
        window.close_dialog(cx);
    }

    /// Comes before all shortcuts, which would otherwise work on what is
    /// behind the popup.
    fn on_key(&mut self, key: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_done {
            return;
        }
        let modifiers = key.modifiers;
        match key.key.as_str() {
            "tab" => {
                let at = KINDS.iter().position(|(kind, _)| *kind == self.kind);
                let step = if modifiers.shift { KINDS.len() - 1 } else { 1 };
                let next = (at.unwrap_or(0) + step) % KINDS.len();
                self.set_kind(KINDS[next].0, window, cx);
            }
            "enter" if modifiers.secondary(cx) => self.confirm(self.at, Open::InTree, window, cx),
            "enter" => self.confirm(self.at, Open::Content, window, cx),
            "up" => self.step(-1, cx),
            "down" => self.step(1, cx),
            "pageup" => self.step(-(PAGE as isize), cx),
            "pagedown" => self.step(PAGE as isize, cx),
            // Not only the text goes, as it would by itself.
            "escape" => self.close(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Everything was looked at, for something that was typed.
    fn finds_nothing(&self, cx: &App) -> bool {
        let is_reading = self.kind != Kind::Commands && self.names.read(cx).is_reading(cx);
        !self.query(cx).trim().is_empty() && self.searching.is_none() && !is_reading
    }

    /// Why there is nothing.
    fn message(&self, cx: &App) -> &'static str {
        let names = self.names.read(cx);
        if self.kind == Kind::Commands {
            "There is no such command."
        } else if self.query(cx).trim().is_empty() {
            match names.len() {
                0 if !names.is_reading(cx) => "No connection is open.",
                _ => "Type a few letters of a name, such as cust, shop.cust, or cust mail.",
            }
        } else if self.searching.is_some() || names.is_reading(cx) {
            "Searching…"
        } else {
            "Nothing has this name."
        }
    }

    fn line(&self, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let look = *cx.look();
        let ix = match self.lines.get(line) {
            Some(Line::Item(ix)) => *ix,
            Some(Line::Heading(heading)) => {
                return div()
                    .px(size(14.))
                    .pt(size(10.))
                    .pb(size(4.))
                    .small_text()
                    .text_color(look.quiet)
                    .child(*heading)
                    .into_any_element();
            }
            None => return Empty.into_any_element(),
        };
        let is_on = ix == self.at;
        let found = self.found(ix, cx);
        let marked = HighlightStyle {
            color: Some(look.accent),
            ..HighlightStyle::default()
        };
        let matched = found.matched.into_iter().map(|range| (range, marked));
        h_flex()
            .id(("found", ix))
            .role(Role::ListBoxOption)
            .aria_label(found.title.clone())
            .aria_selected(is_on)
            .w_full()
            .h(size(40.))
            .px(size(14.))
            .gap(size(12.))
            .rounded(size(12.))
            .when(is_on, |this| this.bg(look.chosen))
            .when(!is_on, |this| {
                this.hover(move |this| this.bg(look.raised.opacity(0.6)))
            })
            .when(found.is_elsewhere, |this| this.opacity(0.75))
            .child(
                Icon::new(found.icon)
                    .size(size(16.))
                    .text_color(ui::icon_color(&found.icon, cx)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .title_font()
                    .text_size(size(14.))
                    .child(StyledText::new(found.title).with_highlights(matched)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .body()
                    .text_color(look.quiet)
                    .child(found.place),
            )
            .children(found.keys.map(|keys| ui::keys(Kbd::format(&keys), cx)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.at = ix;
                this.confirm(ix, Open::Content, window, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    /// How the one at this place looks.
    fn found(&self, ix: usize, cx: &App) -> Found {
        let ix = self.source(ix);
        if let Some(hit) = self.hits.get(ix) {
            let object = &hit.found.object;
            let mut others = self.hits.iter().map(|hit| hit.connection);
            let several = others.any(|id| id != hit.connection);
            return Found {
                icon: object_tree::icon_of(object.kind),
                title: object.short_name().to_owned().into(),
                matched: hit.found.matched.clone(),
                place: place(object, several.then_some(hit.connection), cx).into(),
                keys: None,
                is_elsewhere: false,
            };
        }
        let ix = ix - self.hits.len();
        if let Some(saved) = self.saved.get(ix) {
            return Found {
                icon: IconName::Bookmark,
                title: saved.name.clone().into(),
                matched: Vec::new(),
                place: saved.folder.clone().into(),
                keys: None,
                is_elsewhere: false,
            };
        }
        let entry = &self.shown[ix - self.saved.len()];
        let (icon, keys) = match &entry.action {
            Action::Command(command) => (IconName::ChevronRight, shortcut(command.id, cx)),
            Action::Object(_, TreeNode::Object { object, .. }) => {
                (object_tree::icon_of(object.kind), None)
            }
            Action::Object(_, TreeNode::Connection(_)) => (IconName::Database, None),
            Action::Object(_, TreeNode::Folder(_) | TreeNode::Group { .. }) => {
                (IconName::Folder, None)
            }
        };
        Found {
            icon,
            title: entry.title.clone(),
            matched: entry.matched.clone(),
            place: entry.elsewhere.unwrap_or_default().into(),
            keys,
            is_elsewhere: entry.elsewhere.is_some(),
        }
    }
}

struct Found {
    icon: IconName,
    title: SharedString,
    matched: Vec<Range<usize>>,
    place: SharedString,
    keys: Option<Keystroke>,
    is_elsewhere: bool,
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

impl Render for Finder {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *cx.look();
        let chosen = KINDS.iter().position(|(kind, _)| *kind == self.kind);
        let this = cx.weak_entity();
        let kinds = ui::segments(
            "kinds",
            KINDS.map(|(_, title)| title),
            chosen,
            move |ix, window, cx| {
                let _ = this.update(cx, |this, cx| this.set_kind(KINDS[ix].0, window, cx));
            },
        );
        let headings = self.lines.len() - self.count();
        let wanted = self.count() as f32 * 40. + headings as f32 * 32.;
        // What else is there needs its room, too.
        let room = window.viewport_size().height / window.rem_size() * ui::BASE - 330.;
        let list = match self.lines.is_empty() {
            true => {
                let is_nothing = self.finds_nothing(cx);
                let otter = is_nothing.then(|| ui::otter(Scene::Dive, 240., cx));
                v_flex()
                    .p(size(14.))
                    .gap(size(10.))
                    .body()
                    .text_color(look.quiet)
                    .when(is_nothing, |this| this.items_center())
                    .children(otter.flatten())
                    .child(self.message(cx))
                    .into_any_element()
            }
            false => div()
                .relative()
                .h(size(wanted.min(room.clamp(120., 420.))))
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, ix, _, cx| this.line(ix, cx)),
                    )
                    .size_full(),
                )
                .vertical_scrollbar(&self.list)
                .into_any_element(),
        };
        let secondary = match cfg!(target_os = "macos") {
            true => "⌘ Enter",
            false => "Ctrl Enter",
        };
        let helps = [
            ("Enter", "open"),
            (secondary, "show it in the tree"),
            ("Tab", "look for something else"),
            ("Esc", "close"),
        ];
        v_flex()
            .p(size(12.))
            .gap(size(8.))
            .child(
                ui::field(&self.input, cx)
                    .h(size(44.))
                    .rounded(size(14.))
                    .prefix(Icon::new(IconName::Search).size(size(16.)))
                    .aria_label("Go to an object or run a command"),
            )
            .child(h_flex().child(kinds))
            .child(list)
            .child(
                h_flex()
                    .px(size(14.))
                    .py(size(4.))
                    .gap(size(8.))
                    .small_text()
                    .text_color(look.quiet)
                    .children(helps.into_iter().flat_map(|(keys, what)| {
                        [ui::keys(keys, cx), div().mr(size(4.)).child(what)]
                    })),
            )
    }
}
