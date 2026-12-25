//! A tab about one object of a database: an overview, and its DDL.

#[cfg(test)]
mod mysql_tests;
mod overview;

use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::ButtonVariants as _,
        h_flex,
        input::{Editor, EditorState},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        tab::{Tab, TabBar},
        tooltip::Tooltip,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::{Catalog, Introspect, ObjectKind, ObjectRef, RelationKind, RelationSize},
    ddl::{self, Script},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    features::{debugger, object_tree, query},
    registry::{Document, DocumentEvent, Registry, Saved, TreeAction, TreeNode},
    shell,
    state::{State, connections::ConnectionsEvent},
    ui,
};
use overview::Line;

pub fn register(registry: &mut Registry) {
    registry.document::<ObjectTab>();
    registry.tree_action(TreeAction::new(
        "Overview",
        "1 open",
        |node, _| has_overview(node),
        |node, window, cx| open_node(node, Page::Overview, window, cx),
    ));
    registry.tree_action(
        TreeAction::new(
            "Show DDL",
            "1 open",
            |node, _| matches!(node, TreeNode::Object { .. }),
            |node, window, cx| open_node(node, Page::Ddl, window, cx),
        )
        .rare_on_tables(),
    );
    // Whatever has no better action of its own.
    registry.default_tree_action(TreeAction::new(
        "Open details",
        "1 open",
        |node, _| match node {
            TreeNode::Object { object, .. } => {
                !matches!(object.kind, ObjectKind::Schema | ObjectKind::Database)
            }
            TreeNode::Connection(_) | TreeNode::Folder(_) => false,
        },
        open_details,
    ));
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Page {
    #[default]
    Overview,
    Ddl,
}

fn has_overview(node: &TreeNode) -> bool {
    matches!(node, TreeNode::Object { object, .. } if !object.kind.is_part())
}

/// Source text for what has some, otherwise the overview.
fn open_details(node: &TreeNode, window: &mut Window, cx: &mut App) {
    let TreeNode::Object { connection, object } = node else {
        return;
    };
    let (object, page) = match object.kind {
        // The table says more about a column than its own DDL would.
        ObjectKind::Column => {
            let catalog = State::global(cx).catalogs.read(cx).catalog(*connection);
            let table = catalog.as_ref().and_then(|c| c.relation(&object.name));
            let kind = table.map_or(RelationKind::Table, |table| table.kind);
            let table = ObjectRef::new(ObjectKind::Relation(kind), object.name.clone());
            (table, Page::Overview)
        }
        kind if kind.is_part() || matches!(kind, ObjectKind::Routine(_) | ObjectKind::Event) => {
            (object.clone(), Page::Ddl)
        }
        _ => (object.clone(), Page::Overview),
    };
    open(*connection, object, page, window, cx);
}

fn open_node(node: &TreeNode, page: Page, window: &mut Window, cx: &mut App) {
    if let TreeNode::Object { connection, object } = node {
        open(*connection, object.clone(), page, window, cx);
    }
}

/// What the user is looking at: the selected row of the tree if it has the
/// focus, or else the object in the active tab.
pub fn current(window: &Window, cx: &App) -> Option<TreeNode> {
    match object_tree::has_focus(window, cx) {
        true => object_tree::selected(cx),
        false => any_current(cx),
    }
}

/// The object in the active tab, or the selected row of the tree.
pub fn any_current(cx: &App) -> Option<TreeNode> {
    let tab = shell::active::<ObjectTab>(cx);
    let object = tab.and_then(|tab| tab.read(cx).node());
    object.or_else(|| object_tree::selected(cx))
}

/// Shows an object, in the tab it already has if there is one.
pub fn open(
    connection: Uuid,
    object: ObjectRef,
    page: Page,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ObjectTab> {
    let page = match object.kind.is_part() {
        true => Page::Ddl,
        false => page,
    };
    let known = shell::find::<ObjectTab>(cx, |tab| {
        tab.connection == Some(connection) && tab.object.as_ref() == Some(&object)
    });
    if let Some(tab) = known {
        shell::show(&tab, window, cx);
        tab.update(cx, |tab, cx| tab.set_page(page, cx));
        return tab;
    }
    let saved = Saved {
        connection: Some(connection),
        state: serde_json::to_value(Kept {
            object: Some(object),
            page,
        })
        .unwrap_or_default(),
        text: String::new(),
    };
    shell::open(saved, window, cx)
}

/// What comes back after a restart.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    object: Option<ObjectRef>,
    page: Page,
}

pub struct ObjectTab {
    connection: Option<Uuid>,
    object: Option<ObjectRef>,
    page: Page,
    options: ddl::Options,
    content: Content,
    lines: Vec<Line>,
    scroll: UniformListScrollHandle,
    ddl: Entity<EditorState>,
    /// The text of `ddl`, once it is written.
    script: Option<SharedString>,
    focus_handle: FocusHandle,
    _changes: Subscription,
}

enum Content {
    /// The connection isn't open.
    Offline,
    Reading(#[allow(dead_code, reason = "dropping it stops the work")] Task<()>),
    Failed(SharedString),
    Ready(Arc<Catalog>),
}

impl EventEmitter<DocumentEvent> for ObjectTab {}

impl Document for ObjectTab {
    const KIND: &'static str = "object";

    fn open(saved: Saved, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state: Kept = serde_json::from_value(saved.state).unwrap_or_default();
        let ddl = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
        });
        let connections = State::global(cx).connections.clone();
        let changes = cx.subscribe_in(
            &connections,
            window,
            |this, _, event, window, cx| match event {
                ConnectionsEvent::Opened(id) if this.connection == Some(*id) => {
                    this.read(window, cx);
                }
                _ => {}
            },
        );
        let mut this = Self {
            connection: saved.connection,
            object: state.object,
            page: state.page,
            options: ddl::Options::default(),
            content: Content::Offline,
            lines: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            ddl,
            script: None,
            focus_handle: cx.focus_handle(),
            _changes: changes,
        };
        this.read(window, cx);
        this
    }

    fn save(&self, _: &App) -> Saved {
        let state = Kept {
            object: self.object.clone(),
            page: self.page,
        };
        Saved {
            connection: self.connection,
            state: serde_json::to_value(state).unwrap_or_default(),
            text: String::new(),
        }
    }

    fn title(&self, _: &App) -> SharedString {
        let object = self.object.as_ref();
        let name = object.map_or("Object", ObjectRef::short_name);
        name.to_owned().into()
    }

    fn icon(&self) -> IconName {
        let object = self.object.as_ref();
        object.map_or(IconName::Table2, |object| object_tree::icon_of(object.kind))
    }

    fn connection(&self) -> Option<Uuid> {
        self.connection
    }
}

impl ObjectTab {
    /// The object as a row of the tree would have it.
    pub fn node(&self) -> Option<TreeNode> {
        Some(TreeNode::Object {
            connection: self.connection?,
            object: self.object.clone()?,
        })
    }

    /// Follows an object that got another name, also if this tab shows it or
    /// a part of it.
    pub fn got_name(
        &mut self,
        connection: Uuid,
        old: &ObjectRef,
        new: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(object) = &mut self.object else {
            return;
        };
        if self.connection != Some(connection) || object.name != old.name {
            return;
        }
        let is_it = *object == *old;
        if is_it && old.kind.is_part() {
            object.detail = Some(new.to_owned());
        } else if is_it || (object.kind.is_part() && matches!(old.kind, ObjectKind::Relation(_))) {
            object.name.name = new.to_owned();
        }
        cx.emit(DocumentEvent::Changed);
        self.read(window, cx);
    }

    fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        if self.page != page {
            self.page = page;
            cx.emit(DocumentEvent::Changed);
            cx.notify();
        }
    }

    /// Reads the object, if its connection is open.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connections = State::global(cx).connections.read(cx);
        let connection = self.connection.and_then(|id| connections.connection(id));
        let (Some(connection), Some(object)) = (connection.cloned(), self.object.clone()) else {
            self.content = Content::Offline;
            return cx.notify();
        };
        let catalog = connection.introspect(Introspect::object(&object));
        let size = matches!(object.kind, ObjectKind::Relation(_)).then(|| {
            let name = &object.name;
            connection.sizes(&name.schema, Some(&name.name))
        });
        let work = cx.spawn_in(window, async move |this, cx| {
            let catalog = catalog.recv().await;
            // The rest is worth showing even without the size.
            let size = match size {
                Some(size) => size.recv().await.ok().and_then(Result::ok),
                None => None,
            };
            let size = size.and_then(|sizes| sizes.into_iter().next());
            let _ = this.update_in(cx, |this, window, cx| {
                match catalog {
                    Ok(Ok(catalog)) => this.show(Arc::new(catalog), size, window, cx),
                    Ok(Err(error)) => this.content = Content::Failed(error.message.into()),
                    Err(_) => this.content = Content::Offline,
                }
                cx.notify();
            });
        });
        self.content = Content::Reading(work);
        cx.notify();
    }

    fn show(
        &mut self,
        catalog: Arc<Catalog>,
        size: Option<RelationSize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(object) = &self.object else {
            return;
        };
        let lines = overview::lines(&catalog, object, size.as_ref());
        self.content = match lines {
            Some(lines) => {
                self.lines = lines;
                Content::Ready(catalog)
            }
            None => {
                let kind = object.kind.label();
                Content::Failed(format!("There is no such {kind} any longer.").into())
            }
        };
        self.write_ddl(window, cx);
    }

    /// The DDL of a large schema takes a moment, so it is written elsewhere.
    fn write_ddl(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.script = None;
        let (Content::Ready(catalog), Some(object), Some(connection)) =
            (&self.content, self.object.clone(), self.connection)
        else {
            return;
        };
        let Some(writer) = ui::ddl(connection, cx) else {
            return;
        };
        let (catalog, options) = (catalog.clone(), self.options);
        let script = cx.background_spawn(async move {
            let script = writer.create(&catalog, &object, options);
            // The object is there, or its overview would be missing as well.
            let hidden = || "-- The server doesn't show this user the definition.\n".to_owned();
            script.as_ref().map_or_else(hidden, Script::to_string)
        });
        cx.spawn_in(window, async move |this, cx| {
            let script = script.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if options != this.options {
                    return;
                }
                let script = SharedString::from(script);
                this.script = Some(script.clone());
                this.ddl
                    .update(cx, |ddl, cx| ddl.set_value(script, window, cx));
                cx.notify();
            });
        })
        .detach();
    }

    fn set_options(&mut self, options: ddl::Options, window: &mut Window, cx: &mut Context<Self>) {
        self.options = options;
        self.write_ddl(window, cx);
        cx.notify();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.connection {
            let connections = State::global(cx).connections.clone();
            connections.update(cx, |connections, cx| drop(connections.open(id, cx)));
        }
    }

    fn follow(&mut self, object: ObjectRef, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection {
            window.defer(cx, move |window, cx| {
                open(connection, object, Page::Overview, window, cx);
            });
        }
    }

    fn line(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let line = h_flex().w_full().h(px(28.)).px_4().gap_4().text_sm();
        let share = |width: f32| {
            let mut cell = div().min_w_0().truncate();
            cell.style().flex_grow = Some(width);
            cell.flex_shrink(1.).flex_basis(px(0.))
        };
        match &self.lines[ix] {
            Line::Space => line.into_any_element(),
            Line::Title(title) => line
                .items_end()
                .pb_1()
                .font_weight(FontWeight::SEMIBOLD)
                .child(*title)
                .into_any_element(),
            Line::Head(columns) => line
                .border_b_1()
                .border_color(border)
                .text_xs()
                .text_color(muted)
                .children(
                    columns
                        .iter()
                        .map(|(name, width)| share(*width).child(*name)),
                )
                .into_any_element(),
            Line::Cells(columns, cells) => {
                let is_property = columns[0].0 == "Property";
                let link = theme.link;
                let cells = columns.iter().zip(cells).enumerate();
                let cells = cells.map(|(column, ((_, width), cell))| {
                    let text = cell.text.clone();
                    let target = cell.link.clone();
                    share(*width)
                        .id(("cell", column))
                        .when(is_property && column == 0, |this| this.text_color(muted))
                        .child(one_line(&text))
                        .when(!text.is_empty(), |this| {
                            this.tooltip(move |window, cx| {
                                Tooltip::new(text.clone()).build(window, cx)
                            })
                        })
                        .when_some(target, |this, target| {
                            this.text_color(link).cursor_pointer().on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.follow(target.clone(), window, cx);
                                },
                            ))
                        })
                });
                line.id(("line", ix))
                    .hover(|this| this.bg(theme.list_hover))
                    .children(cells)
                    .into_any_element()
            }
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let debugged = self.connection.zip(self.object.clone());
        let debugged = debugged.filter(|(id, object)| debugger::applies(*id, object, cx));
        let has_overview = self
            .object
            .as_ref()
            .is_some_and(|object| !object.kind.is_part());
        let this = cx.weak_entity();
        let options = self.options;
        let is_ddl = self.page == Page::Ddl;
        let script = self.script.clone();
        let (copied, opened) = (script.clone(), script.clone());
        let connection = self.connection;
        h_flex()
            .flex_shrink_0()
            .h_10()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(has_overview, |bar| {
                bar.child(
                    TabBar::new("pages")
                        .segmented()
                        .small()
                        .selected_index(usize::from(is_ddl))
                        .child(Tab::new().label("Overview"))
                        .child(Tab::new().label("DDL"))
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            let pages = [Page::Overview, Page::Ddl];
                            this.set_page(pages[(*ix).min(1)], cx);
                        })),
                )
            })
            .when_some(self.object.as_ref(), |bar, object| {
                bar.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{} {}", object.kind.label(), full_name(object))),
                )
            })
            .child(div().flex_1())
            .when_some(debugged, |bar, (connection, object)| {
                bar.child(
                    ui::button("debug")
                        .label("Debug…")
                        .icon(IconName::Bug)
                        .small()
                        .ghost()
                        .on_click(move |_, window, cx| {
                            debugger::open(connection, object.clone(), window, cx);
                        }),
                )
            })
            .when(is_ddl, |bar| {
                bar.child(
                    ui::button("include")
                        .label("Include")
                        .small()
                        .ghost()
                        .dropdown_caret(true)
                        .dropdown_menu(move |menu, _, _| {
                            type Flag = fn(&mut ddl::Options) -> &mut bool;
                            let flags: [(&str, Flag); 3] = [
                                ("Owners", |options| &mut options.owners),
                                ("Privileges", |options| &mut options.privileges),
                                ("Comments", |options| &mut options.comments),
                            ];
                            flags.into_iter().fold(menu, |menu, (title, flag)| {
                                let (this, mut changed) = (this.clone(), options);
                                let flag = flag(&mut changed);
                                let checked = std::mem::replace(flag, !*flag);
                                menu.item(PopupMenuItem::new(title).checked(checked).on_click(
                                    move |_, window, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.set_options(changed, window, cx);
                                        });
                                    },
                                ))
                            })
                        }),
                )
                .child(
                    ui::button("copy")
                        .label("Copy")
                        .icon(IconName::Copy)
                        .small()
                        .ghost()
                        .disabled(copied.is_none())
                        .on_click(move |_, window, cx| {
                            if let Some(script) = &copied {
                                let text = ClipboardItem::new_string(script.to_string());
                                cx.write_to_clipboard(text);
                                window.push_notification(Notification::new().message("Copied"), cx);
                            }
                        }),
                )
                .child(
                    ui::button("open-in-editor")
                        .label("Open in editor")
                        .icon(IconName::SquareCode)
                        .small()
                        .ghost()
                        .disabled(opened.is_none())
                        .on_click(move |_, window, cx| {
                            if let Some(script) = &opened {
                                query::open(script, connection, window, cx);
                            }
                        }),
                )
            })
            .child(
                ui::button("refresh")
                    .icon(IconName::RefreshCw)
                    .small()
                    .ghost()
                    .tooltip("Read it again")
                    .on_click(cx.listener(|this, _, window, cx| this.read(window, cx))),
            )
    }
}

/// Lines all have the same height. The tooltip has the text as it is.
fn one_line(text: &SharedString) -> SharedString {
    match text.contains('\n') {
        true => text.split_whitespace().collect::<Vec<_>>().join(" ").into(),
        false => text.clone(),
    }
}

pub fn full_name(object: &ObjectRef) -> String {
    let name = match object.kind {
        ObjectKind::Schema => object.name.schema.clone(),
        _ => object.name.to_string(),
    };
    match &object.detail {
        Some(part) if object.kind.is_part() => format!("{part} of {name}"),
        Some(arguments) => format!("{name}({arguments})"),
        None => name,
    }
}

impl Focusable for ObjectTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ObjectTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = |text: SharedString| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_3()
                .text_color(cx.theme().muted_foreground)
                .child(text)
        };
        let content = match (&self.content, self.page) {
            (Content::Offline, _) => message("This tab needs its connection.".into())
                .child(
                    ui::button("connect")
                        .label("Connect")
                        .outline()
                        .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
                )
                .into_any_element(),
            (Content::Reading(_), _) => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(Spinner::new())
                .into_any_element(),
            (Content::Failed(error), _) => message(error.clone()).into_any_element(),
            (Content::Ready(_), Page::Ddl) => Editor::new(&self.ddl)
                .h(relative(1.))
                .bordered(false)
                .readonly(true)
                .into_any_element(),
            (Content::Ready(_), Page::Overview) => div()
                .relative()
                .size_full()
                .py_2()
                .child(
                    uniform_list(
                        "lines",
                        self.lines.len(),
                        cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                            let range = range.start..range.end.min(this.lines.len());
                            range.map(|ix| this.line(ix, cx)).collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .vertical_scrollbar(&self.scroll)
                .into_any_element(),
        };
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(self.toolbar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}
