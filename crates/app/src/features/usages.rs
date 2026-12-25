//! Where an object is used: by other objects, by name in the text of
//! functions, and in the open tabs.

use gpui_kit::{
    assets::IconName,
    base::{
        actions::{SelectDown, SelectUp},
        dock::DockPlacement,
    },
    component::{
        ActiveTheme as _, Icon, h_flex, input::Position, list::ListItem,
        scroll::ScrollableElement as _, v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::{Evidence, ObjectKind, ObjectRef, Usage, VirtualKey},
    dialect::mentions,
};
use uuid::Uuid;

use crate::{
    features::{
        object::{self, Page},
        object_tree,
        query::QueryEditor,
        virtual_keys,
    },
    registry::{Command, Menu, Place, Registry, Tool, TreeAction, TreeNode},
    shell::{self, Content},
    state::{State, links},
    ui::{self, ActiveLook as _, Letters as _, Scene, size},
};

pub fn register(registry: &mut Registry) {
    registry.tool::<Usages>();
    registry.tree_action(TreeAction::new(
        "Find usages",
        "3 show",
        |node, _| can_find(node),
        find,
    ));
    registry.command(
        Command::new(
            "object.usages",
            "Find usages of the object",
            |window, cx| {
                if let Some(node) = object::current(window, cx) {
                    find(&node, window, cx);
                }
            },
        )
        .menu(Menu::View, "0 find")
        .shortcut("alt-f7")
        .place(Place::new(
            "With an object that can be used by others",
            |cx| object::any_current(cx).is_some_and(|node| can_find(&node)),
        )),
    );
}

fn can_find(node: &TreeNode) -> bool {
    matches!(node, TreeNode::Object { object, .. } if object.kind.has_usages())
}

pub fn find(node: &TreeNode, window: &mut Window, cx: &mut App) {
    let TreeNode::Object { connection, object } = node else {
        return;
    };
    let target = (*connection, object.clone());
    shell::show_tool::<Usages>(window, cx);
    // A new panel is only there after this event.
    window.defer(cx, move |window, cx| {
        shell::focus_tool::<Usages>(window, cx);
        if let Some(tool) = shell::tool::<Usages>(cx) {
            tool.update(cx, |tool, cx| tool.find(target, cx));
        }
    });
}

/// The height of a row, titles included.
const ROW: f32 = 34.;

pub struct Usages {
    target: Option<(Uuid, ObjectRef)>,
    rows: Vec<Row>,
    state: Search,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
}

enum Search {
    Running(#[allow(dead_code, reason = "dropping it stops the search")] Task<()>),
    Failed(SharedString),
    Done,
}

enum Row {
    Title(SharedString),
    Object(Usage),
    /// The column that refers to it.
    Key(VirtualKey),
    Tab {
        content: Content,
        title: SharedString,
        line: usize,
        text: SharedString,
    },
}

impl Tool for Usages {
    const ID: &'static str = "usages";
    const TITLE: &'static str = "Usages";
    const PLACEMENT: DockPlacement = DockPlacement::Bottom;
    const SIZE: Pixels = px(240.);

    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            target: None,
            rows: Vec::new(),
            state: Search::Done,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
        }
    }
}

impl Usages {
    fn find(&mut self, target: (Uuid, ObjectRef), cx: &mut Context<Self>) {
        let (connection, object) = target.clone();
        self.target = Some(target);
        self.selected = None;
        self.rows = key_rows(connection, &object, cx);
        self.rows.append(&mut tab_rows(connection, &object, cx));
        cx.notify();
        let connections = State::global(cx).connections.read(cx);
        let Some(connection) = connections.connection(connection) else {
            self.state = Search::Failed("Connect to look inside the database as well.".into());
            return;
        };
        let usages = connection.usages(&object);
        self.state = Search::Running(cx.spawn(async move |this, cx| {
            let usages = usages.recv().await;
            let _ = this.update(cx, |this, cx| {
                this.state = match usages {
                    Ok(Ok(usages)) => {
                        let mut rows = object_rows(usages);
                        rows.append(&mut this.rows);
                        this.rows = rows;
                        Search::Done
                    }
                    Ok(Err(error)) => Search::Failed(error.message.into()),
                    Err(_) => Search::Failed("The connection was closed.".into()),
                };
                cx.notify();
            });
        }));
    }

    /// The names of the objects that use it.
    #[cfg(test)]
    pub fn found(&self) -> Vec<String> {
        let names = self.rows.iter().filter_map(|row| match row {
            Row::Object(usage) => Some(usage.object.short_name().to_owned()),
            Row::Key(key) => Some(key.table.name.clone()),
            _ => None,
        });
        names.collect()
    }

    fn again(&mut self, cx: &mut Context<Self>) {
        if let Some(target) = self.target.clone() {
            self.find(target, cx);
        }
    }

    /// To the next row that isn't a title.
    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let is_row = |ix: &usize| !matches!(self.rows[*ix], Row::Title(_));
        let next = match (self.selected, down) {
            (Some(ix), true) => (ix + 1..self.rows.len()).find(is_row),
            (Some(ix), false) => (0..ix).rev().find(is_row),
            (None, _) => (0..self.rows.len()).find(is_row),
        };
        if let Some(ix) = next {
            self.selected = Some(ix);
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn open(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        match (self.rows.get(ix), &self.target) {
            (Some(Row::Object(usage)), Some((connection, _))) => {
                let (connection, object) = (*connection, usage.object.clone());
                let is_text = matches!(usage.evidence, Evidence::Text { .. });
                // What was found is in the source text, not in the data.
                let is_view = matches!(object.kind, ObjectKind::Relation(_));
                let page = match is_text || is_view || object.kind.is_part() {
                    true => Page::Ddl,
                    false => Page::Overview,
                };
                window.defer(cx, move |window, cx| {
                    object::open(connection, object, page, window, cx);
                });
            }
            (Some(Row::Key(_)), Some((connection, _))) => {
                let connection = *connection;
                window.defer(cx, move |window, cx| {
                    virtual_keys::show(connection, window, cx);
                });
            }
            (Some(Row::Tab { content, line, .. }), _) => {
                shell::show_content(content, window, cx);
                if let Some(query) = content.downcast::<QueryEditor>() {
                    let editor = query.read(cx).editor.clone();
                    let position = Position::new(line.saturating_sub(1) as u32, 0);
                    window.defer(cx, move |window, cx| {
                        editor.update(cx, |editor, cx| {
                            editor.set_cursor_position(position, window, cx);
                        });
                    });
                }
            }
            _ => {}
        }
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let look = *cx.look();
        let selected = self.selected == Some(ix);
        // Nothing quieter can be read on what is chosen.
        let quiet = if selected { look.text } else { look.quiet };
        let (icon, name, detail, code) = match &self.rows[ix] {
            Row::Title(title) => {
                return h_flex()
                    .h(size(ROW))
                    .px(size(18.))
                    .items_end()
                    .pb(size(6.))
                    .small_text()
                    .text_color(look.quiet)
                    .child(title.clone())
                    .into_any_element();
            }
            Row::Object(usage) => {
                let object = &usage.object;
                let (line, code) = match &usage.evidence {
                    Evidence::Dependency => (String::new(), None),
                    Evidence::Text { line, text } => (format!(", line {line}"), Some(text.clone())),
                };
                let name = match object.kind.is_part() {
                    true => format!("{}.{}", object.name, object.short_name()),
                    false => object.name.to_string(),
                };
                let detail = format!("{}{line}", upper(object.kind.label()));
                (object_tree::icon_of(object.kind), name, detail, code)
            }
            Row::Key(key) => (
                IconName::Link2,
                format!("{} ({})", key.table, key.columns.join(", ")),
                "Virtual key".to_owned(),
                None,
            ),
            Row::Tab {
                content,
                title,
                line,
                text,
            } => (
                content.icon(cx),
                title.to_string(),
                format!("Open tab, line {line}"),
                Some(text.to_string()),
            ),
        };
        let line = h_flex()
            .w_full()
            .min_w_0()
            .gap(size(12.))
            .body()
            .child(
                Icon::new(icon)
                    .size(size(15.))
                    .flex_shrink_0()
                    .text_color(ui::icon_color(&icon, cx)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(size(420.))
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .children(code),
            )
            .child(div().flex_shrink_0().text_color(quiet).child(detail));
        div()
            .h(size(ROW))
            .w_full()
            .px(size(8.))
            .child(
                ListItem::new(ix)
                    .size_full()
                    .px(size(10.))
                    .py_0()
                    .rounded(size(10.))
                    .selected(selected)
                    .when(selected, |item| item.bg(look.chosen))
                    .accessibility_label(name)
                    .child(line)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.selected = Some(ix);
                        cx.notify();
                        match event.click_count() {
                            2 => this.open(ix, window, cx),
                            _ => this.focus_handle.focus(window, cx),
                        }
                    })),
            )
            .into_any_element()
    }

    /// How many places there are.
    fn count(&self) -> usize {
        let rows = self.rows.iter();
        rows.filter(|row| !matches!(row, Row::Title(_))).count()
    }

    fn header(&self, object: &ObjectRef, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *cx.look();
        let state: SharedString = match &self.state {
            Search::Running(_) => "Searching…".into(),
            Search::Failed(error) => error.clone(),
            Search::Done => match self.count() {
                0 => SharedString::default(),
                count => format!("in {}", ui::count(count, "place", "places")).into(),
            },
        };
        let color = match self.state {
            Search::Failed(_) => look.danger,
            _ => look.quiet,
        };
        let name = match object.kind.is_part() {
            true => format!("{}.{}", object.name.name, object.short_name()),
            false => object::full_name(object),
        };
        ui::bar()
            .px(size(14.))
            .gap(size(8.))
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(relative(0.6))
                    .truncate()
                    .part_title()
                    .child(format!("Usages of {name}")),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .body()
                    .text_color(color)
                    .child(state),
            )
            .child(ui::gap())
            .child(
                ui::icon_button("again", IconName::RefreshCw, "Search again", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.again(cx))),
            )
    }
}

/// The first letter in upper case.
fn upper(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(letters).collect()
}

/// An otter with a sentence, as low as the panel is.
fn nothing(scene: Scene, text: &'static str, cx: &App) -> Div {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap(size(10.))
        .overflow_hidden()
        .body()
        .text_color(cx.look().quiet)
        .children(ui::otter(scene, 180., cx))
        .child(text)
}

fn object_rows(usages: Vec<Usage>) -> Vec<Row> {
    let (certain, by_name): (Vec<_>, Vec<_>) = usages
        .into_iter()
        .partition(|usage| usage.evidence == Evidence::Dependency);
    let mut rows = Vec::new();
    for (title, usages) in [
        ("The database knows that these depend on it", certain),
        (
            "Functions with this name in their text, which may mean something else",
            by_name,
        ),
    ] {
        if !usages.is_empty() {
            rows.push(Row::Title(title.into()));
            rows.extend(usages.into_iter().map(Row::Object));
        }
    }
    rows
}

/// Virtual keys that refer to a table, or to one of its columns.
fn key_rows(connection: Uuid, object: &ObjectRef, cx: &App) -> Vec<Row> {
    let keys = links::keys(connection, cx);
    let refer = keys.iter().filter(|key| {
        key.references == object.name
            && match object.kind {
                ObjectKind::Relation(_) => true,
                ObjectKind::Column => key
                    .referenced_columns
                    .iter()
                    .any(|column| column == object.short_name()),
                _ => false,
            }
    });
    let mut rows: Vec<Row> = refer.cloned().map(Row::Key).collect();
    if !rows.is_empty() {
        rows.insert(0, Row::Title("Virtual keys that refer to it".into()));
    }
    rows
}

/// Where the text of an open tab with the same connection has the name.
fn tab_rows(connection: Uuid, object: &ObjectRef, cx: &App) -> Vec<Row> {
    let Some(dialect) = ui::dialect(connection, cx) else {
        return Vec::new();
    };
    // The schema of a column says nothing about how the column is written.
    let schema = (!object.kind.is_part() && object.kind.is_in_schema())
        .then_some(object.name.schema.as_str());
    let mut rows = Vec::new();
    for content in shell::contents(cx) {
        if content.connection(cx) != Some(connection) {
            continue;
        }
        let text = content.save(cx).text;
        let found = mentions(&text, dialect.lex_rules(), object.short_name(), schema);
        rows.extend(found.into_iter().map(|mention| Row::Tab {
            content: content.clone(),
            title: content.title(cx),
            line: mention.line,
            text: mention.text.into(),
        }));
    }
    if !rows.is_empty() {
        rows.insert(
            0,
            Row::Title("Open tabs with this name in their text".into()),
        );
    }
    rows
}

impl Focusable for Usages {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Usages {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((_, object)) = self.target.clone() else {
            let text = "Right-click a table, column, or function and choose Find usages.";
            return nothing(Scene::Float, text, cx)
                .track_focus(&self.focus_handle)
                .into_any_element();
        };
        let list = uniform_list(
            "usages",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                let range = range.start..range.end.min(this.rows.len());
                range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let is_nowhere = self.count() == 0 && matches!(self.state, Search::Done);
        let nothing =
            is_nowhere.then(|| nothing(Scene::Dive, "Nothing uses it, as far as can be seen.", cx));
        v_flex()
            .size_full()
            .child(self.header(&object, cx))
            .child(
                div()
                    .id("usage-list")
                    .key_context("Tree")
                    .track_focus(&self.focus_handle)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.step(false, cx)))
                    .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.step(true, cx)))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if let ("enter", Some(ix)) = (event.keystroke.key.as_str(), this.selected) {
                            this.open(ix, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .children(nothing)
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
            .into_any_element()
    }
}
