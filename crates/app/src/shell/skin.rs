//! How the dock looks: documents on a rounded sheet with their tabs above,
//! panels at the sides without a frame, and those at the bottom on a sheet of
//! their own below a row with their names.

use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui_kit::{
    assets::IconName,
    base::{
        ResizeHandleContext, cached_unless_a11y,
        dock::{
            DockArea, DockAreaRenderer, DockContext, DockPlacement, DragPanel, DropIndicator,
            NodeId, PanelId, PanelState, PanelView, TabGroupContext, TabGroupRenderer,
        },
    },
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::ButtonVariants as _,
        dock::{DockSkin, PanelHandle},
        h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _},
        v_flex,
    },
    prelude::*,
    *,
};

use super::{documents, groups, tool_panel};
use crate::{
    registry::{Registry, commands},
    state::{State, connections::ConnectionState},
    ui::{self, ActiveLook as _, DragPreview, Letters as _, Scene, size},
};

/// The row with the names of the panels at the bottom.
const STRIP: f32 = 34.;
const TABS: f32 = 40.;
const RADIUS: f32 = 16.;

/// The toolkit's own for what can't be seen, such as resizing.
struct Skin(Rc<DockSkin>);

pub fn dock_area(window: &mut Window, cx: &mut App) -> Entity<DockArea> {
    let mut skin = None;
    let area = cx.new(|cx| {
        let usual = skin.insert(DockSkin::new(cx)).clone();
        DockArea::new("main", None, window, cx).with_renderer(Rc::new(Skin(usual)))
    });
    // It updates the area, which has to exist by then.
    if let Some(skin) = skin {
        skin.set_split_divider_line_visible(false, cx);
    }
    area
}

fn strip_height(window: &Window) -> Pixels {
    size(STRIP).to_pixels(window.rem_size())
}

impl DockAreaRenderer for Skin {
    fn frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.0.frame(window, cx)
    }

    fn center_frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        let frame = self.0.center_frame(window, cx);
        let has_strip = cx.global::<Shape>().has_bottom;
        // Otherwise the panels at the bottom bring it.
        if !has_strip && cx.global::<Shape>().is_start {
            return frame.pb(size(8.));
        }
        frame.when(!has_strip, |this| {
            this.relative().pb(size(STRIP)).child(
                strip(None, cx)
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(strip_height(window)),
            )
        })
    }

    fn split_frame(
        &self,
        node: NodeId,
        axis: Axis,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let frame = self.0.split_frame(node, axis, window, cx);
        let is_empty = cx.global::<Shape>().empty == Some(node);
        frame
            .bg(cx.look().window)
            .when(is_empty, |this| this.child(nothing_open(cx)))
    }

    fn render_split_handle(
        &self,
        handle: &ResizeHandleContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.0.render_split_handle(handle, window, cx)
    }

    /// `ui::size` needs the window, which isn't here. The toolkit's own strip
    /// is nearly as high, and the row fits into it.
    fn closed_dock_extent(&self, placement: DockPlacement) -> Pixels {
        match placement {
            DockPlacement::Bottom => px(STRIP),
            _ => px(0.),
        }
    }

    fn render_dock(
        &self,
        dock: &DockContext,
        content: AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let line = div().absolute().bg(cx.look().window);
        let line = match dock.placement() {
            DockPlacement::Left => line.top_0().bottom_0().right_0().w(px(1.)),
            DockPlacement::Right => line.top_0().bottom_0().left_0().w(px(1.)),
            _ => line.left_0().right_0().top_0().h(px(1.)),
        };
        // The areas are apart, so there is no line between them. The handle
        // still shows up below the mouse.
        div()
            .relative()
            .size_full()
            .child(self.0.render_dock(dock, content, window, cx))
            .child(line)
            .into_any_element()
    }

    fn build_placeholder(
        &self,
        state: &PanelState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn PanelView>> {
        self.0.build_placeholder(state, window, cx)
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(Group {
            usual: self.0.tab_group_renderer(),
            scroll: ScrollHandle::new(),
            shown: Rc::default(),
        })
    }
}

/// One group of tabs or panels.
struct Group {
    usual: Rc<dyn TabGroupRenderer>,
    scroll: ScrollHandle,
    /// The tab that was last scrolled to.
    shown: Rc<std::cell::Cell<(Option<PanelId>, Pixels)>>,
}

/// What is where. The dock can't be asked while it draws, so this is looked up
/// just before.
#[derive(Default)]
struct Shape {
    sides: HashMap<PanelId, DockPlacement>,
    /// The tools that are somewhere.
    tools: Vec<&'static str>,
    has_bottom: bool,
    is_split: bool,
    /// There is neither a tab nor a connection, nor anything going on in a
    /// panel. Their names would only be in the way then.
    is_start: bool,
    /// The node that fills the middle as long as there is no tab.
    empty: Option<NodeId>,
}

impl Global for Shape {}

/// Has to run before the dock draws.
pub(super) fn look_up(cx: &mut App) {
    let dock = super::dock(cx).read(cx);
    let documents = super::documents(cx).read(cx);
    let is_empty = documents.is_ready() && documents.is_empty();
    let center = dock.layout(DockPlacement::Center).filter(|_| is_empty);
    let connections = State::global(cx).connections.read(cx);
    let is_busy = Registry::global(cx)
        .tools
        .iter()
        .any(|tool| (tool.is_busy)(cx));
    let mut shape = Shape {
        is_start: is_empty && !is_busy && connections.active().is_none(),
        empty: center.map(|tree| tree.root().id()),
        has_bottom: dock.has_dock(DockPlacement::Bottom),
        is_split: groups::is_split(cx),
        ..Shape::default()
    };
    for side in tool_panel::SIDES {
        let panels = dock.layout(side).into_iter().flat_map(|tree| tree.panels());
        for id in panels {
            shape.sides.insert(id, side);
            shape
                .tools
                .extend(dock.panel(id).map(|panel| panel.panel_name(cx)));
        }
    }
    cx.set_global(shape);
}

/// The side of the window that a group is on.
fn side(group: &TabGroupContext, cx: &App) -> DockPlacement {
    let sides = &cx.global::<Shape>().sides;
    let first = group.panels().first();
    let side = first.and_then(|panel| sides.get(&panel.panel_id(cx)));
    side.copied().unwrap_or(DockPlacement::Center)
}

impl TabGroupRenderer for Group {
    fn frame(&self, group: &TabGroupContext, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let is_split = side(group, cx) == DockPlacement::Center && cx.global::<Shape>().is_split;
        div()
            .id("tab-group")
            .bg(cx.look().window)
            .when(is_split, |this| this.px(size(4.)))
    }

    fn content_frame(
        &self,
        group: &TabGroupContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let frame = div().id("tab-group-content").relative();
        match side(group, cx) {
            DockPlacement::Center | DockPlacement::Bottom => {
                frame.bg(cx.look().sheet).rounded(size(RADIUS))
            }
            _ => frame,
        }
    }

    fn render_tab_bar(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        match side(group, cx) {
            DockPlacement::Center => self.tabs(group, window, cx),
            DockPlacement::Bottom => strip(Some(group), cx)
                .h(strip_height(window))
                .into_any_element(),
            side => names(group, side, cx),
        }
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if group.is_collapsed() {
            return Empty.into_any_element();
        }
        let is_sheet = matches!(
            side(group, cx),
            DockPlacement::Center | DockPlacement::Bottom
        );
        let style = StyleRefinement::default().absolute().size_full();
        div()
            .id("tab-content")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(cached_unless_a11y(panel, style, window))
            .when(is_sheet, |this| {
                this.child(ui::round_corners(RADIUS, cx.look().window))
            })
            .into_any_element()
    }

    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.usual.render_drop_indicator(indicator, window, cx)
    }
}

fn has_connections(cx: &App) -> bool {
    let connections = State::global(cx).connections.read(cx);
    connections.profiles().next().is_some()
}

/// The name of a connection that is being opened.
fn connecting(cx: &App) -> Option<SharedString> {
    let connections = State::global(cx).connections.read(cx);
    let mut profiles = connections.profiles();
    profiles
        .find(|profile| connections.state(profile.id) == ConnectionState::Connecting)
        .map(|profile| profile.name.clone().into())
}

/// The middle without any tab.
fn nothing_open(cx: &App) -> impl IntoElement + use<> {
    let run = |id: &'static str| {
        move |_: &ClickEvent, window: &mut Window, cx: &mut App| commands::run(id, window, cx)
    };
    let has_connections = has_connections(cx);
    let page = match (connecting(cx), has_connections) {
        (Some(name), _) => ui::empty(Scene::Pair, format!("Connecting to {name}…"), ""),
        (None, true) => ui::empty(
            Scene::Sleep,
            "No open tabs",
            "Open a table on the left, or write a query.",
        )
        .child(
            ui::primary_button("empty-query", "New query")
                .icon(IconName::Plus)
                .on_click(run("query.new")),
        ),
        (None, false) => ui::welcome()
            .child(
                ui::primary_button("welcome-add", "Add connection")
                    .icon(IconName::Plus)
                    .on_click(run("connection.add")),
            )
            .child(
                ui::plain_button("welcome-url", "Paste a URL")
                    .icon(IconName::Link)
                    .on_click(run("connection.open_url")),
            )
            .child(
                ui::plain_button("welcome-file", "Open a database file")
                    .icon(IconName::Folder)
                    .on_click(run("connection.open_file")),
            )
            .below(
                h_flex()
                    .mt(size(16.))
                    .gap(size(8.))
                    .body()
                    .text_color(cx.look().quiet)
                    .child("A URL looks like this:")
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(cx.look().code)
                            .child("postgres://user@localhost:5432/database"),
                    ),
            ),
    };
    v_flex()
        .size_full()
        .child(
            h_flex()
                .flex_shrink_0()
                .h(size(TABS))
                .pl(size(14.))
                .gap(size(4.))
                .items_end()
                .when(!has_connections, |this| {
                    this.child(front_tab(cx).child("Welcome").pr(size(14.)))
                })
                .child(new_tab(cx)),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .rounded(size(RADIUS))
                .bg(cx.look().sheet)
                .child(page),
        )
}

fn new_tab(cx: &App) -> Div {
    div().mb(size(5.)).child(
        ui::icon_button("new-tab", IconName::Plus, "New query", cx)
            .tooltip(commands::with_shortcut("New query", "query.new", cx))
            .on_click(|_, window, cx| commands::run("query.new", window, cx)),
    )
}

impl Group {
    fn tabs(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> AnyElement {
        let look = *cx.look();
        // The room for the tabs is only known once they were drawn. It changes
        // with a split, with the window, and with the button that lists them all.
        let shown = group.active_panel().map(|panel| panel.panel_id(cx));
        let now = (shown, self.scroll.bounds().size.width);
        if self.shown.replace(now) != now {
            self.scroll.scroll_to_item(group.active_ix());
            window.request_animation_frame();
        }
        let tabs: Vec<_> = group.panels().iter().enumerate().collect();
        let tabs: Vec<_> = tabs
            .into_iter()
            .map(|(ix, panel)| tab(group, ix, panel, window, cx))
            .collect();
        let is_long = self.scroll.max_offset().x > px(0.) && tabs.len() > 1;
        let list = group.active_panel().cloned().filter(|_| is_long);
        let to_end = group.clone();
        h_flex()
            .id("tabs")
            .flex_shrink_0()
            .w_full()
            .h(size(TABS))
            .pl(size(14.))
            .gap(size(4.))
            .items_end()
            .child(
                h_flex()
                    .id("tab-list")
                    .role(Role::TabList)
                    .min_w_0()
                    .h_full()
                    .items_end()
                    .gap(size(4.))
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .children(tabs),
            )
            .child(new_tab(cx))
            // Dropped here, a tab becomes the last one.
            .child(
                div()
                    .id("after-tabs")
                    .flex_1()
                    .h_full()
                    .when(group.is_droppable(), |this| {
                        this.on_drop(move |drag: &DragPanel, window, cx| {
                            to_end.drop_panel(drag.clone(), None, true, window, cx);
                        })
                    }),
            )
            .children(list.map(|panel| {
                div().mb(size(5.)).child(
                    ui::icon_button("all-tabs", IconName::ChevronDown, "All tabs", cx)
                        .dropdown_menu(move |menu, _, cx| {
                            groups::list_tabs(panel.panel_id(cx), menu, cx)
                        }),
                )
            }))
            .text_color(look.quiet)
            .into_any_element()
    }
}

fn front_tab(cx: &App) -> Div {
    let look = cx.look();
    h_flex()
        .flex_shrink_0()
        .h(size(36.))
        .pl(size(12.))
        .pr(size(8.))
        .gap(size(8.))
        .rounded_t(size(12.))
        .bg(look.sheet)
        .text_color(look.text)
        .title_font()
        .body()
}

fn tab(
    group: &TabGroupContext,
    ix: usize,
    panel: &Arc<dyn PanelView>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let look = *cx.look();
    let id = panel.panel_id(cx);
    let is_front = ix == group.active_ix();
    let document = documents::by_panel(id, cx);
    let Some(document) = document else {
        // A panel that is about to go back to its side.
        return match PanelHandle::of(panel) {
            Some(handle) => handle.title(window, cx),
            None => Empty.into_any_element(),
        };
    };
    let face = document.read(cx).face(cx);
    let (closed, middle) = (document.clone(), document.clone());
    let row = match is_front {
        true => front_tab(cx),
        false => h_flex()
            .flex_shrink_0()
            .h(size(30.))
            .mb(size(5.))
            .pl(size(12.))
            .pr(size(8.))
            .gap(size(8.))
            .rounded(size(10.))
            .title_font()
            .body()
            .text_color(look.quiet)
            .hover(move |this| this.bg(look.raised.opacity(0.5)).text_color(look.text)),
    };
    let is_split = cx.global::<Shape>().is_split;
    let (to, before) = (group.clone(), group.clone());
    let title = face.title.clone();
    let handle = PanelHandle::of(panel).map(|handle| handle.panel());
    row.id(("tab", id.as_u64()))
        .role(Role::Tab)
        .aria_label(title.clone())
        .aria_selected(is_front)
        .child(
            Icon::new(face.icon)
                .size(size(14.))
                .when(is_front, |icon| icon.text_color(look.accent)),
        )
        .child(div().max_w(size(220.)).truncate().child(title.clone()))
        .when(face.is_unsaved, |this| {
            this.child(
                div()
                    .size(size(8.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(look.key)
                    .id("unsaved")
                    .aria_label("Not saved"),
            )
        })
        .children(face.color.map(|color| ui::color_dot(color, cx)))
        // Without a second group, the title bar and the water say it.
        .children(
            face.environment
                .filter(|_| is_split)
                .and_then(|environment| ui::environment_tag(environment, cx)),
        )
        .child(
            ui::button("close-tab")
                .icon(IconName::X)
                .xsmall()
                .ghost()
                .accessibility_label("Close tab")
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    documents::close(&closed, window, cx);
                }),
        )
        .on_click(move |_, window, cx| {
            to.select_tab(ix, window, cx);
        })
        .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
            cx.stop_propagation();
            documents::close(&middle, window, cx);
        })
        .when_some(group.drag_panel(ix, cx), |this, drag| {
            this.on_drag(drag, move |drag, offset, _, cx| {
                cx.stop_propagation();
                drag.set_drag_offset(offset);
                cx.new(|_| DragPreview(title.clone()))
            })
        })
        .when(group.is_droppable(), |this| {
            this.drag_over::<DragPanel>(|this, _, _, cx| this.bg(cx.theme().drop_target))
                .on_drop(move |drag: &DragPanel, window, cx| {
                    cx.stop_propagation();
                    before.drop_panel(drag.clone(), Some(ix), true, window, cx);
                })
        })
        .context_menu(move |menu, window, cx| match &handle {
            Some(handle) => handle.dropdown_menu(menu, window, cx),
            None => menu,
        })
        .into_any_element()
}

/// One panel in a row of names.
struct Name {
    id: &'static str,
    title: SharedString,
    /// Its place in the group, if it is there.
    at: Option<(usize, Arc<dyn PanelView>)>,
}

fn name_of(ix: usize, panel: &Arc<dyn PanelView>, cx: &App) -> Name {
    let id = panel.panel_name(cx);
    let tool = Registry::global(cx).tools.iter().find(|tool| tool.id == id);
    Name {
        id,
        title: tool.map_or("Unknown", |tool| tool.title).into(),
        at: Some((ix, panel.clone())),
    }
}

/// Shows a panel, or hides its side if it was on show already.
fn pick(id: &'static str, is_on: bool, side: DockPlacement, window: &mut Window, cx: &mut App) {
    // The dock is in use right now.
    window.defer(cx, move |window, cx| {
        if is_on {
            return super::dock(cx).update(cx, |dock, cx| dock.toggle_dock(side, window, cx));
        }
        let tools = Registry::global(cx).tools.iter();
        let show = tools
            .into_iter()
            .find(|tool| tool.id == id)
            .map(|tool| tool.show);
        if let Some(show) = show {
            show(window, cx);
        }
    });
}

/// The names of panels in one group, with everything one can do to them.
fn name_row(
    names: Vec<Name>,
    group: Option<&TabGroupContext>,
    side: DockPlacement,
    draw: fn(ElementId, SharedString, bool, &App) -> ui::Observed,
    cx: &App,
) -> Vec<AnyElement> {
    let node = group.map(TabGroupContext::node);
    let is_open = group.is_some_and(|group| !group.is_collapsed());
    let active = group.map(TabGroupContext::active_ix);
    let drawn = names.into_iter().map(|name| {
        let ix = name.at.as_ref().map(|(ix, _)| *ix);
        let is_on = is_open && ix.is_some() && ix == active;
        let element_id = ElementId::from(SharedString::from(format!("panel-{}", name.id)));
        let (id, title) = (name.id, name.title.clone());
        let chosen = draw(element_id, name.title, is_on, cx).on_click(move |_, window, cx| {
            // Those at the sides have nothing to hide behind.
            if side == DockPlacement::Bottom || !is_on {
                pick(id, is_on, side, window, cx);
            }
        });
        let Some((_, panel)) = name.at else {
            return chosen.into_any_element();
        };
        let handle = PanelHandle::of(&panel).map(|handle| handle.panel());
        chosen
            .when_some(node, |this, node| {
                let drag = DragPanel::new(panel.panel_id(cx), node);
                this.on_drag(drag, move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| DragPreview(title.clone()))
                })
            })
            .context_menu(move |menu, window, cx| match &handle {
                Some(handle) => handle.dropdown_menu(menu, window, cx),
                None => menu,
            })
            .into_any_element()
    });
    drawn.collect()
}

/// Above the panels at the left or the right.
fn names(group: &TabGroupContext, side: DockPlacement, cx: &App) -> AnyElement {
    let shown = group.active_panel().map(|panel| panel.panel_name(cx));
    // Nothing to choose from as long as there is nothing at all.
    if side == DockPlacement::Left && shown == Some("object_tree") && !has_connections(cx) {
        return Empty.into_any_element();
    }
    let look = cx.look();
    let panels = group.panels().iter().enumerate();
    let names = panels.map(|(ix, panel)| name_of(ix, panel, cx)).collect();
    let draw = |id, title, is_on, cx: &App| ui::segment(id, title, is_on, cx);
    let handle = group
        .active_panel()
        .and_then(PanelHandle::of)
        .map(|handle| handle.panel());
    h_flex()
        .flex_shrink_0()
        .w_full()
        .h(size(TABS))
        .px(size(8.))
        .gap(size(4.))
        .child(
            h_flex()
                .id("panel-names")
                .min_w_0()
                .overflow_hidden()
                .role(Role::TabList)
                .gap(size(2.))
                .p(size(3.))
                .rounded(size(13.))
                .bg(look.field)
                .children(name_row(names, Some(group), side, draw, cx)),
        )
        .child(ui::gap())
        // The left side is hidden with its shortcut, and never in the way.
        .when(side == DockPlacement::Right, |this| {
            this.child(
                ui::icon_button("panel-menu", IconName::Ellipsis, "More", cx).dropdown_menu(
                    move |menu, window, cx| match &handle {
                        Some(handle) => handle.dropdown_menu(menu, window, cx),
                        None => menu,
                    },
                ),
            )
            .child(
                ui::icon_button("hide-panel", IconName::X, "Hide", cx).on_click(
                    move |_, window, cx| {
                        window.defer(cx, move |window, cx| {
                            super::dock(cx)
                                .update(cx, |dock, cx| dock.toggle_dock(side, window, cx));
                        });
                    },
                ),
            )
        })
        .into_any_element()
}

/// The names of the panels at the bottom. Some are always offered.
fn strip(group: Option<&TabGroupContext>, cx: &App) -> Div {
    let look = *cx.look();
    let is_open = group.is_some_and(|group| !group.is_collapsed());
    if cx.global::<Shape>().is_start && !is_open {
        return div().w_full().bg(look.window);
    }
    let panels = group.map_or(&[][..], TabGroupContext::panels);
    let mut names: Vec<Name> = Vec::new();
    let everywhere = &cx.global::<Shape>().tools;
    let mut here: Vec<_> = panels
        .iter()
        .enumerate()
        .map(|(ix, panel)| name_of(ix, panel, cx))
        .collect();
    let tools = Registry::global(cx).tools.iter();
    let mut offered: Vec<_> = tools.filter(|tool| tool.offered).collect();
    offered.sort_by_key(|tool| tool.title);
    for tool in offered {
        if let Some(ix) = here.iter().position(|name| name.id == tool.id) {
            names.push(here.remove(ix));
        } else if !everywhere.contains(&tool.id) {
            names.push(Name {
                id: tool.id,
                title: tool.title.into(),
                at: None,
            });
        }
    }
    names.extend(here);
    let draw = |id, title: SharedString, is_on, cx: &App| {
        let look = *cx.look();
        ui::segment(id, title, is_on, cx)
            .px(size(10.))
            .text_size(size(12.5))
            .text_color(if is_on { look.text } else { look.quiet })
    };
    h_flex()
        .flex_shrink_0()
        .w_full()
        .px(size(8.))
        .gap(size(2.))
        .bg(look.window)
        .children(name_row(names, group, DockPlacement::Bottom, draw, cx))
        .child(ui::gap())
        .when(is_open, |this| {
            this.child(
                ui::icon_button("hide-bottom", IconName::ChevronDown, "Hide", cx)
                    .size(size(26.))
                    .on_click(|_, window, cx| {
                        pick("", true, DockPlacement::Bottom, window, cx);
                    }),
            )
        })
}
