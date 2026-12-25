//! All objects of two databases in a tree, with what is different about them.
//! The user can tick those that they want to change.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use gpui_kit::{
    assets::IconName,
    base::actions::{SelectDown, SelectLeft, SelectRight, SelectUp},
    component::{
        Icon, Sizable as _,
        button::ButtonVariants as _,
        checkbox::Checkbox,
        h_flex,
        input::{InputEvent, InputState},
        list::ListItem,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    catalog::{ObjectKind, ObjectRef},
    compare::{Item, State},
};

use super::{state_color, state_icon};
use crate::{
    features::object_tree::icon_of,
    ui::{self, ActiveLook as _, Letters as _, size},
};

const ROW_HEIGHT: f32 = 30.;
const PAGE: isize = 20;

pub enum DiffTreeEvent {
    /// Another object is selected.
    Selected,
    /// Others are ticked.
    Ticked,
    /// An object or a column of it isn't the same under a new name after all.
    Rejected(ObjectRef, Option<String>),
}

pub struct DiffTree {
    items: Arc<Vec<Item>>,
    /// Without one, objects can only be looked at.
    can_tick: bool,
    ticked: HashSet<ObjectRef>,
    /// Those that come along with the ticked ones, and why.
    drawn_in: HashMap<ObjectRef, SharedString>,
    shown: Vec<State>,
    /// Closed groups, and open objects.
    toggled: HashSet<Place>,
    filter: Entity<InputState>,
    rows: Vec<Row>,
    selected: Option<Place>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Place {
    /// A schema, or everything that is in none.
    Group(String),
    Item(ObjectRef),
    Part(ObjectRef, usize),
}

struct Row {
    place: Place,
    depth: usize,
    /// In the list of all objects.
    item: Option<usize>,
    expanded: Option<bool>,
}

impl EventEmitter<DiffTreeEvent> for DiffTree {}

fn title(state: State) -> &'static str {
    match state {
        State::Missing => "Only there",
        State::Different => "Different",
        State::Extra => "Only here",
        State::Same => "Same",
    }
}

const STATES: [State; 4] = [State::Missing, State::Different, State::Extra, State::Same];

/// The schema an object is listed under.
fn group(object: &ObjectRef) -> &str {
    &object.name.schema
}

fn name(object: &ObjectRef) -> String {
    match (object.kind, &object.detail) {
        (ObjectKind::Schema, _) => object.name.schema.clone(),
        (ObjectKind::Routine(_), Some(arguments)) => format!("{}({arguments})", object.name.name),
        _ => object.name.name.clone(),
    }
}

impl DiffTree {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter objects"));
        cx.subscribe(&filter, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.arrange(cx);
            }
        })
        .detach();
        Self {
            items: Arc::default(),
            can_tick: false,
            ticked: HashSet::new(),
            drawn_in: HashMap::new(),
            shown: vec![State::Missing, State::Different, State::Extra],
            toggled: HashSet::new(),
            filter,
            rows: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    /// Objects of another comparison. Those that are ticked stay so. Others
    /// are ticked if `ticks` says so.
    pub fn set_items(
        &mut self,
        items: &[Item],
        ticks: impl Fn(&Item) -> Option<bool>,
        can_tick: bool,
        cx: &mut Context<Self>,
    ) {
        let kept = |item: &&Item| {
            item.state != State::Same
                && ticks(item).unwrap_or_else(|| self.ticked.contains(&item.object))
        };
        let ticked = items.iter().filter(kept);
        self.ticked = ticked.map(|item| item.object.clone()).collect();
        self.items = Arc::new(items.to_vec());
        self.can_tick = can_tick;
        self.drawn_in.clear();
        self.arrange(cx);
        let is_there = |place: &Place| self.rows.iter().any(|row| row.place == *place);
        if !self.selected.as_ref().is_some_and(is_there) {
            let first = self.rows.iter().find(|row| row.item.is_some());
            self.selected = first.map(|row| row.place.clone());
        }
        cx.emit(DiffTreeEvent::Selected);
    }

    /// Ticks the objects that aren't in `known`, unless they would be dropped.
    pub fn tick_new(&mut self, known: &HashSet<ObjectRef>, cx: &mut Context<Self>) {
        let new = self.items.iter().filter(|item| {
            matches!(item.state, State::Missing | State::Different) && !known.contains(&item.object)
        });
        let new: Vec<_> = new.map(|item| item.object.clone()).collect();
        if !new.is_empty() {
            self.ticked.extend(new);
            cx.emit(DiffTreeEvent::Ticked);
            cx.notify();
        }
    }

    pub fn set_drawn_in(
        &mut self,
        drawn_in: impl IntoIterator<Item = (ObjectRef, SharedString)>,
        cx: &mut Context<Self>,
    ) {
        self.drawn_in = drawn_in.into_iter().collect();
        cx.notify();
    }

    /// Those that are ticked, in the order of the list.
    pub fn ticked(&self) -> Vec<ObjectRef> {
        let objects = self.items.iter().map(|item| &item.object);
        objects
            .filter(|object| self.ticked.contains(object))
            .cloned()
            .collect()
    }

    /// The object that is selected, or one of whose parts is.
    pub fn selected(&self) -> Option<&Item> {
        let object = match self.selected.as_ref()? {
            Place::Group(_) => return None,
            Place::Item(object) | Place::Part(object, _) => object,
        };
        self.items.iter().find(|item| item.object == *object)
    }

    fn count(&self, state: State) -> usize {
        self.items.iter().filter(|item| item.state == state).count()
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter.read(cx).value().trim().to_lowercase();
        let fits = |item: &Item| {
            let was = item.was.as_ref().map(|was| was.name.to_lowercase());
            self.shown.contains(&item.state)
                && (filter.is_empty()
                    || name(&item.object).to_lowercase().contains(&filter)
                    || was.is_some_and(|was| was.contains(&filter))
                    || item.object.kind.label().contains(&filter))
        };
        let mut rows = Vec::new();
        let mut current: Option<(&str, bool)> = None;
        // Schemas come first in the list, but belong to their own group.
        let mut items: Vec<_> = self.items.iter().enumerate().collect();
        items.sort_by_key(|(_, item)| group(&item.object));
        for (ix, item) in items.into_iter().filter(|(_, item)| fits(item)) {
            let own = group(&item.object);
            if current.is_none_or(|(name, _)| name != own) {
                let place = Place::Group(own.to_owned());
                let is_open = !self.toggled.contains(&place);
                rows.push(Row {
                    place,
                    depth: 0,
                    item: None,
                    expanded: Some(is_open),
                });
                current = Some((own, is_open));
            }
            if !current.is_some_and(|(_, is_open)| is_open) {
                continue;
            }
            let place = Place::Item(item.object.clone());
            let has_parts = item.state == State::Different && !item.parts.is_empty();
            let is_open = has_parts && self.toggled.contains(&place);
            rows.push(Row {
                place,
                depth: 1,
                item: Some(ix),
                expanded: has_parts.then_some(is_open),
            });
            if is_open {
                rows.extend((0..item.parts.len()).map(|part| Row {
                    place: Place::Part(item.object.clone(), part),
                    depth: 2,
                    item: Some(ix),
                    expanded: None,
                }));
            }
        }
        self.rows = rows;
        cx.notify();
    }

    fn at(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows.iter().position(|row| row.place == *selected)
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else { return };
        self.selected = Some(row.place.clone());
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        cx.emit(DiffTreeEvent::Selected);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return;
        };
        let ix = self
            .at()
            .map_or(0, |ix| ix.saturating_add_signed(by).min(last));
        self.select(ix, cx);
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        let place = self.rows[ix].place.clone();
        if self.rows[ix].expanded.is_some() {
            if !self.toggled.remove(&place) {
                self.toggled.insert(place);
            }
            self.arrange(cx);
        }
    }

    fn left(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.at() else { return };
        if self.rows[ix].expanded == Some(true) {
            return self.toggle(ix, cx);
        }
        let depth = self.rows[ix].depth;
        if let Some(parent) = self.rows[..ix].iter().rposition(|row| row.depth < depth) {
            self.select(parent, cx);
        }
    }

    fn right(&mut self, cx: &mut Context<Self>) {
        let Some(ix) = self.at() else { return };
        match self.rows[ix].expanded {
            Some(false) => self.toggle(ix, cx),
            Some(true) => self.select(ix + 1, cx),
            None => {}
        }
    }

    /// The objects that the box of a row stands for.
    fn objects(&self, row: &Row) -> Vec<ObjectRef> {
        let items = self.items.iter();
        let all = items.filter(|item| match &row.place {
            Place::Group(name) => {
                group(&item.object) == name
                    && self.shown.contains(&item.state)
                    && item.state != State::Same
            }
            Place::Item(object) => item.object == *object && item.state != State::Same,
            Place::Part(..) => false,
        });
        all.map(|item| item.object.clone()).collect()
    }

    fn tick(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else { return };
        let objects = self.objects(row);
        if !self.can_tick || objects.is_empty() {
            return;
        }
        let are_ticked = objects.iter().all(|object| self.ticked.contains(object));
        for object in objects {
            match are_ticked {
                true => self.ticked.remove(&object),
                false => self.ticked.insert(object),
            };
        }
        cx.emit(DiffTreeEvent::Ticked);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        if keys.modifiers.modified() {
            return;
        }
        match keys.key.as_str() {
            "space" => self.at().into_iter().for_each(|ix| self.tick(ix, cx)),
            "enter" => self.at().into_iter().for_each(|ix| self.toggle(ix, cx)),
            "home" => self.select(0, cx),
            "end" => self.select(self.rows.len().saturating_sub(1), cx),
            "pageup" => self.step(-PAGE, cx),
            "pagedown" => self.step(PAGE, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// How many there are of each kind. A click hides or shows them.
    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let look = *cx.look();
        let chips = STATES.map(|state| {
            let is_shown = self.shown.contains(&state);
            let count = self.count(state);
            let (background, color) = match state {
                State::Missing => look.development,
                State::Different => look.key_tag,
                State::Extra => (look.removed, look.text),
                State::Same => (look.raised, look.text),
            };
            ui::button(title(state))
                .xsmall()
                .ghost()
                .h(size(22.))
                .px(size(8.))
                .rounded(px(11.))
                .accessibility_label(title(state))
                .tooltip(match is_shown {
                    true => "Click to hide them",
                    false => "Click to show them",
                })
                .when(is_shown, |chip| chip.bg(background))
                .child(
                    h_flex()
                        .gap(size(4.))
                        .text_size(size(11.5))
                        .text_color(if is_shown { color } else { look.quiet })
                        .child(ui::grouped(count))
                        .child(title(state).to_lowercase()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    match this.shown.iter().position(|shown| *shown == state) {
                        Some(ix) => drop(this.shown.remove(ix)),
                        None => this.shown.push(state),
                    }
                    this.arrange(cx);
                }))
        });
        v_flex()
            .flex_shrink_0()
            .pb(size(6.))
            .gap(size(6.))
            .child(h_flex().flex_wrap().gap(size(6.)).children(chips))
            .child(ui::search_field(&self.filter, cx).aria_label("Filter"))
    }

    fn check(&self, ix: usize, row: &Row, label: &str, cx: &mut Context<Self>) -> Option<Checkbox> {
        let objects = self.objects(row);
        if !self.can_tick || objects.is_empty() {
            return None;
        }
        let is_in = |object: &&ObjectRef| self.ticked.contains(*object);
        let ticked = objects.iter().filter(is_in).count();
        let comes_along = objects.iter().any(|o| self.drawn_in.contains_key(o));
        let is_partly = (ticked > 0 && ticked < objects.len()) || (ticked == 0 && comes_along);
        Some(
            Checkbox::new(("tick", ix))
                .tab_stop(false)
                .accessibility_label(format!("Change {label}"))
                .checked(ticked == objects.len())
                .indeterminate(is_partly)
                .on_click(cx.listener(move |this, _, _, cx| this.tick(ix, cx))),
        )
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = &self.rows[ix];
        let look = *cx.look();
        let selected = self.selected.as_ref() == Some(&row.place);
        // Nothing quieter can be read on what is chosen.
        let quiet = if selected { look.text } else { look.quiet };
        let item = row.item.map(|item| &self.items[item]);
        let mut state = item.map(|item| item.state);
        let mut reject = None;
        let (icon, label, detail) = match (&row.place, item) {
            (Place::Part(object, part), Some(item)) => {
                let part = &item.parts[*part];
                state = Some(part.state);
                let label = match &part.was {
                    Some(was) => format!("{} (was {was})", part.name),
                    None => part.name.clone(),
                };
                if part.was.is_some() && part.kind == Some(ObjectKind::Column) {
                    reject = Some((object.clone(), Some(part.name.clone())));
                }
                let detail = match part.state {
                    State::Missing => part.wanted.clone(),
                    State::Extra => part.now.clone(),
                    _ => format!("{} → {}", or_nothing(&part.now), or_nothing(&part.wanted)),
                };
                (part.kind.map(icon_of), label, detail)
            }
            (_, Some(item)) => {
                let object = &item.object;
                let label = match &item.was {
                    Some(was) if item.state != State::Extra => {
                        reject = Some((object.clone(), None));
                        format!("{} (was {})", name(object), was.name)
                    }
                    Some(was) => was.name.clone(),
                    None => name(object),
                };
                let detail = match self.drawn_in.get(object) {
                    Some(why) => format!("{} · {why}", object.kind.label()),
                    None => object.kind.label().to_owned(),
                };
                (Some(icon_of(object.kind)), label, detail)
            }
            (Place::Group(name), None) if name.is_empty() => (
                Some(IconName::Database),
                "Database".into(),
                String::default(),
            ),
            (Place::Group(name), None) => (Some(IconName::Layers), name.clone(), String::default()),
            _ => return div().into_any_element(),
        };
        let one_line = |text: String| -> SharedString {
            let text: String = text.chars().take(300).collect();
            text.split_whitespace().collect::<Vec<_>>().join(" ").into()
        };
        let arrow = row.expanded.map(|expanded| {
            Icon::new(match expanded {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            })
            .size(size(14.))
            .text_color(quiet)
        });
        let check = self.check(ix, row, &label, cx);
        let line = h_flex()
            .h(size(ROW_HEIGHT))
            .w_full()
            .gap(size(8.))
            .pl(size(row.depth as f32 * 14.))
            .body()
            .child(
                div()
                    .id(("arrow", ix))
                    .w(size(14.))
                    .flex_shrink_0()
                    .children(arrow)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle(ix, cx);
                        cx.stop_propagation();
                    })),
            )
            .when(self.can_tick && row.depth < 2, |line| {
                line.child(div().w(size(16.)).flex_shrink_0().children(check))
            })
            .children(state.map(|state| {
                Icon::new(state_icon(state))
                    .size(size(14.))
                    .text_color(state_color(state, cx))
            }))
            .children(icon.map(|icon| {
                Icon::new(icon)
                    .size(size(14.))
                    .text_color(ui::icon_color(&icon, cx))
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .when(row.item.is_none(), |name| name.title_font())
                    .child(one_line(label.clone())),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .small_text()
                    .text_color(quiet)
                    .when(row.depth < 2, |detail| detail.text_right())
                    .child(one_line(detail)),
            )
            .children(reject.map(|(object, column)| {
                ui::button(("reject", ix))
                    .label("Not the same")
                    .xsmall()
                    .ghost()
                    .tooltip("Take back that it only has another name")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(DiffTreeEvent::Rejected(object.clone(), column.clone()));
                        cx.stop_propagation();
                    }))
            }));
        let state = state.map_or(String::new(), |state| format!(", {}", title(state)));
        ListItem::new(ix)
            .w_full()
            .px(size(8.))
            .py_0()
            .rounded(size(10.))
            .selected(selected)
            .when(selected, |line| line.bg(look.chosen))
            .accessibility_label(format!("{label}{state}"))
            .child(line)
            .on_mouse_down(MouseButton::Left, {
                let this = cx.weak_entity();
                move |_, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.focus.focus(window, cx);
                        this.select(ix, cx);
                    });
                }
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 && ix < this.rows.len() {
                    this.toggle(ix, cx);
                }
            }))
            .into_any_element()
    }
}

fn or_nothing(text: &str) -> &str {
    match text {
        "" => "nothing",
        text => text,
    }
}

impl Focusable for DiffTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DiffTree {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = uniform_list(
            "objects",
            self.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                let range = range.start.min(this.rows.len())..range.end.min(this.rows.len());
                range.map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full();
        let differs = self.items.iter().any(|item| item.state != State::Same);
        let nothing = self.rows.is_empty().then(|| {
            let text = match (self.items.is_empty(), differs) {
                (true, _) => "There is nothing in either of them.",
                (_, false) => "Everything is the same.",
                _ => "Nothing fits the filter.",
            };
            div()
                .p(size(12.))
                .body()
                .text_color(cx.look().quiet)
                .child(text)
        });
        v_flex()
            .size_full()
            .p(size(8.))
            .child(self.header(cx))
            .child(
                div()
                    .id("differences")
                    .key_context("Tree")
                    .track_focus(&self.focus)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.step(-1, cx)))
                    .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.step(1, cx)))
                    .on_action(cx.listener(|this, _: &SelectLeft, _, cx| this.left(cx)))
                    .on_action(cx.listener(|this, _: &SelectRight, _, cx| this.right(cx)))
                    .on_key_down(cx.listener(Self::on_key))
                    .children(nothing)
                    .child(list)
                    .vertical_scrollbar(&self.scroll),
            )
    }
}
