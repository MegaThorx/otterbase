//! A tab about one object of a database: an overview, and its DDL.

#[cfg(test)]
mod mysql_tests;
mod overview;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use gpui_kit::{
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Icon, WindowExt as _, h_flex,
        input::{Editor, EditorState},
        notification::Notification,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::{Catalog, Introspect, ObjectKind, ObjectRef, RelationKind, RelationSize},
    data::Reference,
    ddl::{self, Script},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    features::{debugger, design, object_tree, query},
    registry::{Document, DocumentEvent, Registry, Saved, TreeAction, TreeNode},
    shell,
    state::{State, connections::ConnectionsEvent},
    ui::{self, ActiveLook as _, Letters as _, NoteKind, Scene, menus::Entry, size},
};
use overview::{Line, Look, Pages};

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
    Keys,
    Privileges,
    /// The definition.
    Ddl,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Keys => "Keys and indexes",
            Self::Privileges => "Privileges",
            Self::Ddl => "Definition",
        }
    }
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
    pages: Pages,
    /// The lines of the page that is shown.
    list: ListState,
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
            pages: Pages::default(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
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
            self.reset();
            cx.emit(DocumentEvent::Changed);
            cx.notify();
        }
    }

    /// The page that is shown. Another version of the object may not have the
    /// one that was chosen.
    fn page(&self) -> Page {
        match self.has(self.page) {
            true => self.page,
            false => Page::Overview,
        }
    }

    /// Whether there is anything to see on a page.
    fn has(&self, page: Page) -> bool {
        let object = self.object.as_ref();
        let is_part = object.is_some_and(|object| object.kind.is_part());
        match page {
            Page::Overview => !is_part,
            Page::Ddl => true,
            // Not known before it is read.
            _ if !matches!(self.content, Content::Ready(_)) => self.page == page,
            Page::Keys => !self.pages.keys.is_empty(),
            Page::Privileges => !self.pages.privileges.is_empty(),
        }
    }

    fn lines(&self) -> &[Line] {
        match self.page() {
            Page::Overview => &self.pages.overview,
            Page::Keys => &self.pages.keys,
            Page::Privileges => &self.pages.privileges,
            Page::Ddl => &[],
        }
    }

    /// Starts at the top of the page.
    fn reset(&mut self) {
        self.list.reset(self.lines().len());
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
        // Nothing points at a view.
        let is_table = matches!(object.kind, ObjectKind::Relation(kind)
            if !matches!(kind, RelationKind::View | RelationKind::MaterializedView));
        let details = is_table.then(|| connection.describe_table(&object.name));
        let work = cx.spawn_in(window, async move |this, cx| {
            let catalog = catalog.recv().await;
            // The rest is worth showing even without the size.
            let size = match size {
                Some(size) => size.recv().await.ok().and_then(Result::ok),
                None => None,
            };
            let size = size.and_then(|sizes| sizes.into_iter().next());
            let details = match details {
                Some(details) => details.recv().await.ok().and_then(Result::ok),
                None => None,
            };
            let incoming = details.flatten().map(|details| details.referenced_by);
            let incoming = incoming.unwrap_or_default();
            let _ = this.update_in(cx, |this, window, cx| {
                match catalog {
                    Ok(Ok(catalog)) => this.show(Arc::new(catalog), size, &incoming, window, cx),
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
        incoming: &[Reference],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(object) = &self.object else {
            return;
        };
        let pages = overview::lines(&catalog, object, size.as_ref(), incoming);
        self.content = match pages {
            Some(pages) => {
                self.pages = pages;
                Content::Ready(catalog)
            }
            None => {
                let kind = object.kind.label();
                Content::Failed(format!("There is no such {kind} any longer.").into())
            }
        };
        self.reset();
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
        let look = *cx.look();
        let lines = self.lines();
        let Some(line) = lines.get(ix) else {
            return div().into_any_element();
        };
        let row = h_flex().w_full().h(size(30.)).px(size(14.)).gap(size(14.));
        let share = |width: f32| {
            let mut cell = div().min_w_0().truncate();
            cell.style().flex_grow = Some(width);
            cell.flex_shrink(1.).flex_basis(px(0.))
        };
        let title = |title: Option<&'static str>| {
            div()
                .flex_1()
                .flex_basis(px(0.))
                .part_title()
                .text_size(size(15.))
                .children(title)
        };
        let content = match line {
            Line::Title(text) => title(Some(text))
                .when(ix > 0, |title| title.pt(size(18.)))
                .pb(size(8.))
                .into_any_element(),
            Line::Titles(one, other) => h_flex()
                .gap(size(20.))
                .pt(size(18.))
                .child(title(*one))
                .when_some(*other, |row, other| match one {
                    Some(_) => row.child(title(Some(other))),
                    None => row.child(title(Some(other))).flex_row_reverse(),
                })
                .into_any_element(),
            Line::Facts(facts) => h_flex()
                .gap(size(10.))
                .children(facts.iter().map(|(name, value)| {
                    v_flex()
                        .flex_1()
                        .flex_basis(px(0.))
                        .min_w_0()
                        .px(size(16.))
                        .py(size(14.))
                        .rounded(size(14.))
                        .bg(look.window)
                        .child(
                            div()
                                .truncate()
                                .text_size(size(12.5))
                                .text_color(look.quiet)
                                .child(*name),
                        )
                        .child(
                            div()
                                .truncate()
                                .title_font()
                                .font_weight(FontWeight::EXTRA_BOLD)
                                .text_size(size(20.))
                                .child(value.clone()),
                        )
                }))
                .into_any_element(),
            Line::Head(columns) => row
                .rounded_t(size(14.))
                .bg(look.window)
                .title_font()
                .text_size(size(12.5))
                .text_color(look.quiet)
                .children(columns.iter().map(|(name, width)| {
                    share(*width)
                        .when(is_check(name), |cell| cell.text_center())
                        .child(*name)
                }))
                .into_any_element(),
            Line::Cells(columns, cells) => {
                let cells = columns.iter().zip(cells).enumerate();
                let cells =
                    cells.map(|(at, (column, cell))| self.cell(at, share(column.1), cell, cx));
                row.id(("line", ix))
                    .border_b_1()
                    .border_color(look.row_line)
                    .hover(|this| this.bg(look.window))
                    .children(cells.collect::<Vec<_>>())
                    .into_any_element()
            }
            Line::References(both) => {
                let sides = [&both.0, &both.1].into_iter().enumerate();
                let sides = sides.map(|(side, reference)| {
                    let place = div().flex_1().flex_basis(px(0.)).min_w_0();
                    let Some(reference) = reference else {
                        return place.into_any_element();
                    };
                    let target = reference.link.clone();
                    place
                        .id(("reference", side))
                        .test_support()
                        .role(Role::Link)
                        .aria_label(reference.title.clone())
                        .cursor_pointer()
                        .rounded(size(12.))
                        .hover(|this| this.opacity(0.85))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.follow(target.clone(), window, cx);
                        }))
                        .child(design::note(
                            NoteKind::Info,
                            reference.title.clone(),
                            reference.text.clone(),
                            cx,
                        ))
                        .into_any_element()
                });
                // Without any from here, the others start at the left.
                let is_alone = !lines[..ix]
                    .iter()
                    .rev()
                    .any(|line| matches!(line, Line::Titles(Some(_), _)));
                h_flex()
                    .items_start()
                    .gap(size(20.))
                    .pt(size(8.))
                    .when(is_alone, |row| row.flex_row_reverse())
                    .children(sides.collect::<Vec<_>>())
                    .into_any_element()
            }
        };
        div()
            .w_full()
            .px(size(20.))
            .when(ix == 0, |this| this.pt(size(8.)))
            .when(ix + 1 == lines.len(), |this| this.pb(size(20.)))
            .child(content)
            .into_any_element()
    }

    fn cell(
        &self,
        at: usize,
        place: Div,
        cell: &overview::Cell,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let look = *cx.look();
        let text = cell.text.clone();
        if text.is_empty() {
            return place.into_any_element();
        }
        let icon = |icon, color| {
            h_flex()
                .size_full()
                .justify_center()
                .child(Icon::new(icon).size(size(14.)).text_color(color))
                .into_any_element()
        };
        let content = match cell.look {
            Look::Check => icon(IconName::Check, look.accent),
            Look::Key => icon(IconName::KeyRound, look.key),
            _ => one_line(&text).into_any_element(),
        };
        let target = cell.link.clone();
        place
            .id(("cell", at))
            .when(cell.look == Look::Quiet, |this| this.text_color(look.quiet))
            .when(cell.look == Look::Code, |this| {
                this.font_family(cx.theme().mono_font_family.clone())
            })
            .child(content)
            .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
            .when_some(target, |this, target| {
                this.text_color(look.accent)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.follow(target.clone(), window, cx);
                    }))
            })
            .into_any_element()
    }

    /// The name of the object, and what is done with it most.
    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let look = *cx.look();
        let object = self.object.as_ref();
        let icon = self.icon();
        ui::bar()
            .px(size(14.))
            .gap(size(8.))
            .child(
                Icon::new(icon)
                    .size(size(18.))
                    .flex_shrink_0()
                    .text_color(ui::icon_color(&icon, cx)),
            )
            .when_some(object, |bar, object| {
                bar.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .part_title()
                        .text_size(size(17.))
                        .child(full_name(object)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .body()
                        .text_color(look.quiet)
                        .child(object.kind.label()),
                )
            })
            .child(ui::gap())
            .children(self.actions(cx))
            .child(self.more(cx))
    }

    /// The first two things a double click or the menu of the tree would do.
    fn actions(&self, cx: &App) -> Vec<AnyElement> {
        // The titles in the tree, with those of the buttons.
        const ACTIONS: [(&str, &str, IconName); 6] = [
            ("Open data", "Open rows", IconName::Table2),
            ("Run…", "Run…", IconName::Play),
            ("Design table", "Design", IconName::Pencil),
            ("Design", "Design", IconName::Pencil),
            ("Edit definition", "Edit definition", IconName::Pencil),
            ("Edit…", "Edit…", IconName::Pencil),
        ];
        let Some(node) = self.node() else {
            return Vec::new();
        };
        let all = &Registry::global(cx).tree_actions;
        let found = ACTIONS.into_iter().filter_map(|(title, label, icon)| {
            let mut all = all.iter();
            let action = all.find(|it| it.title == title && (it.applies)(&node, cx))?;
            Some((action.run, label, icon))
        });
        let buttons = found.take(2).enumerate().map(|(ix, (run, label, icon))| {
            let button = match ix {
                0 => ui::primary_button("first", label),
                _ => ui::plain_button("second", label),
            };
            let node = node.clone();
            button
                .icon(icon)
                .on_click(move |_, window, cx| run(&node, window, cx))
                .into_any_element()
        });
        buttons.collect()
    }

    fn more(&self, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.weak_entity();
        let entries = move |_: &mut Window, cx: &mut App| {
            let Some(tab) = this.upgrade() else {
                return Vec::new();
            };
            let tab = tab.read(cx);
            let mut entries = Vec::new();
            let debugged = tab.connection.zip(tab.object.clone());
            let debugged = debugged.filter(|(id, object)| debugger::applies(*id, object, cx));
            entries.extend(debugged.map(|(connection, object)| {
                Entry::new("Debug…", "1 run", move |window, cx| {
                    debugger::open(connection, object.clone(), window, cx);
                })
            }));
            let again = this.clone();
            entries.push(Entry::new("Read it again", "2 read", move |window, cx| {
                let _ = again.update(cx, |this, cx| this.read(window, cx));
            }));
            if tab.page() == Page::Ddl {
                type Flag = fn(&mut ddl::Options) -> &mut bool;
                let flags: [(&str, Flag); 3] = [
                    ("With owners", |options| &mut options.owners),
                    ("With privileges", |options| &mut options.privileges),
                    ("With comments", |options| &mut options.comments),
                ];
                entries.extend(flags.into_iter().map(|(title, flag)| {
                    let (this, mut changed) = (this.clone(), tab.options);
                    let flag = flag(&mut changed);
                    let checked = std::mem::replace(flag, !*flag);
                    Entry::new(title, "3 with", move |window, cx| {
                        let _ = this.update(cx, |this, cx| this.set_options(changed, window, cx));
                    })
                    .checked(checked)
                }));
            }
            entries
        };
        ui::menus::more_button("more", entries, cx)
    }

    /// The pages, and what can be done with the definition.
    fn pages(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = [Page::Overview, Page::Keys, Page::Privileges, Page::Ddl];
        let pages: Vec<_> = pages.into_iter().filter(|page| self.has(*page)).collect();
        let titles: Vec<_> = pages.iter().map(|page| page.title()).collect();
        let shown = pages.iter().position(|page| *page == self.page());
        let this = cx.weak_entity();
        let is_ddl = self.page() == Page::Ddl;
        let is_ready = self.script.is_some();
        h_flex()
            .flex_shrink_0()
            .min_h(size(32.))
            .px(size(20.))
            .pb(size(8.))
            .gap(size(6.))
            .when(pages.len() > 1, |row| {
                row.child(ui::segments("pages", titles, shown, move |ix, _, cx| {
                    let _ = this.update(cx, |this, cx| this.set_page(pages[ix], cx));
                }))
            })
            .child(ui::gap())
            .when(is_ddl, |row| {
                row.child(
                    ui::ghost_button("copy", "Copy")
                        .icon(IconName::Copy)
                        .disabled(!is_ready)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(script) = &this.script {
                                let text = ClipboardItem::new_string(script.to_string());
                                cx.write_to_clipboard(text);
                                window.push_notification(Notification::new().message("Copied"), cx);
                            }
                        })),
                )
                .child(
                    ui::ghost_button("open-in-editor", "Open in editor")
                        .icon(IconName::SquareCode)
                        .disabled(!is_ready)
                        .on_click(cx.listener(|this, _, window, cx| {
                            if let Some(script) = this.script.clone() {
                                let connection = this.connection;
                                window.defer(cx, move |window, cx| {
                                    query::open(&script, connection, window, cx);
                                });
                            }
                        })),
                )
            })
    }
}

/// Whether a column only has check marks.
fn is_check(name: &str) -> bool {
    matches!(
        name,
        "Not null" | "Unique" | "May grant it" | "May add others"
    )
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
        let content = match (&self.content, self.page()) {
            (Content::Offline, _) => ui::empty(
                Scene::Sleep,
                "Not connected",
                "This page needs its connection.",
            )
            .child(
                ui::plain_button("connect", "Connect")
                    .on_click(cx.listener(|this, _, _, cx| this.connect(cx))),
            )
            .into_any_element(),
            (Content::Reading(_), _) => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(Spinner::new())
                .into_any_element(),
            (Content::Failed(error), _) => {
                ui::empty(Scene::Dive, "It can't be shown", error.clone())
                    .child(
                        ui::plain_button("again", "Try again")
                            .on_click(cx.listener(|this, _, window, cx| this.read(window, cx))),
                    )
                    .into_any_element()
            }
            (Content::Ready(_), Page::Ddl) => Editor::new(&self.ddl)
                .h(relative(1.))
                .bordered(false)
                .readonly(true)
                .into_any_element(),
            (Content::Ready(_), _) => div()
                .relative()
                .size_full()
                .body()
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
        v_flex()
            .size_full()
            .track_focus(&self.focus_handle)
            .child(self.bar(cx))
            .child(self.pages(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}
