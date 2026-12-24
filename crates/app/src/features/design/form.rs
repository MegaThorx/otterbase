//! Forms that are described rather than built. The fields say how to read and
//! write a model, and follow from it: when the model changes, so may they.

use std::{collections::HashMap, rc::Rc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{
            Editor, EditorState, Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp,
        },
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};

use crate::features::query::completion;

const LABEL_WIDTH: Pixels = px(104.);
/// More suggestions than anybody reads.
const SUGGESTED: usize = 9;

type Get<M, T> = Rc<dyn Fn(&M) -> T>;
type Set<M, T> = Rc<dyn Fn(&mut M, T)>;
type ScopeOf<M> = Rc<dyn Fn(&M, &App) -> completion::Scope>;
type Act<M> = Rc<dyn Fn(&mut M)>;
type Suggest<M> = Rc<dyn Fn(&M) -> Vec<SharedString>>;

pub enum Kind<M> {
    Text {
        get: Get<M, String>,
        set: Set<M, String>,
        /// What the user may want to write.
        suggest: Option<Suggest<M>>,
        placeholder: &'static str,
        mono: bool,
    },
    /// SQL on several lines, with completion.
    Code {
        get: Get<M, String>,
        set: Set<M, String>,
        /// What the text is a part of.
        scope: ScopeOf<M>,
        lines: f32,
    },
    Flag {
        get: Get<M, bool>,
        set: Set<M, bool>,
    },
    Choice {
        get: Get<M, String>,
        set: Set<M, String>,
        /// The values with their titles.
        options: Get<M, Vec<(String, SharedString)>>,
    },
    /// Several names in an order.
    List {
        get: Get<M, Vec<String>>,
        set: Set<M, Vec<String>>,
        options: Get<M, Vec<String>>,
    },
    Button {
        icon: IconName,
        act: Act<M>,
    },
    /// Text to read.
    Note(SharedString),
}

pub struct Field<M> {
    pub id: SharedString,
    pub label: SharedString,
    pub kind: Kind<M>,
    /// Stands in the same line as the one before.
    pub beside: bool,
    /// Buttons behind it.
    actions: Vec<(IconName, &'static str, Act<M>)>,
}

impl<M: 'static> Field<M> {
    fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, kind: Kind<M>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind,
            beside: false,
            actions: Vec::new(),
        }
    }

    pub fn text(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        get: impl Fn(&M) -> String + 'static,
        set: impl Fn(&mut M, String) + 'static,
    ) -> Self {
        let kind = Kind::Text {
            get: Rc::new(get),
            set: Rc::new(set),
            suggest: None,
            placeholder: "",
            mono: false,
        };
        Self::new(id, label, kind)
    }

    pub fn code(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        lines: f32,
        scope: impl Fn(&M, &App) -> completion::Scope + 'static,
        get: impl Fn(&M) -> String + 'static,
        set: impl Fn(&mut M, String) + 'static,
    ) -> Self {
        let kind = Kind::Code {
            get: Rc::new(get),
            set: Rc::new(set),
            scope: Rc::new(scope),
            lines,
        };
        Self::new(id, label, kind)
    }

    pub fn flag(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        get: impl Fn(&M) -> bool + 'static,
        set: impl Fn(&mut M, bool) + 'static,
    ) -> Self {
        let (get, set) = (Rc::new(get), Rc::new(set));
        Self::new(id, label, Kind::Flag { get, set })
    }

    pub fn choice(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        options: impl Fn(&M) -> Vec<(String, SharedString)> + 'static,
        get: impl Fn(&M) -> String + 'static,
        set: impl Fn(&mut M, String) + 'static,
    ) -> Self {
        let kind = Kind::Choice {
            get: Rc::new(get),
            set: Rc::new(set),
            options: Rc::new(options),
        };
        Self::new(id, label, kind)
    }

    pub fn list(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        options: impl Fn(&M) -> Vec<String> + 'static,
        get: impl Fn(&M) -> Vec<String> + 'static,
        set: impl Fn(&mut M, Vec<String>) + 'static,
    ) -> Self {
        let kind = Kind::List {
            get: Rc::new(get),
            set: Rc::new(set),
            options: Rc::new(options),
        };
        Self::new(id, label, kind)
    }

    pub fn button(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        icon: IconName,
        act: impl Fn(&mut M) + 'static,
    ) -> Self {
        let act = Rc::new(act);
        Self::new(id, label, Kind::Button { icon, act })
    }

    pub fn note(id: impl Into<SharedString>, text: impl Into<SharedString>) -> Self {
        Self::new(id, "", Kind::Note(text.into()))
    }

    pub fn suggest(mut self, items: impl Fn(&M) -> Vec<SharedString> + 'static) -> Self {
        if let Kind::Text { suggest, .. } = &mut self.kind {
            *suggest = Some(Rc::new(items));
        }
        self
    }

    pub fn placeholder(mut self, text: &'static str) -> Self {
        if let Kind::Text { placeholder, .. } = &mut self.kind {
            *placeholder = text;
        }
        self
    }

    pub fn mono(mut self) -> Self {
        if let Kind::Text { mono, .. } = &mut self.kind {
            *mono = true;
        }
        self
    }

    pub fn beside(mut self) -> Self {
        self.beside = true;
        self
    }

    pub fn action(
        mut self,
        icon: IconName,
        title: &'static str,
        act: impl Fn(&mut M) + 'static,
    ) -> Self {
        self.actions.push((icon, title, Rc::new(act)));
        self
    }
}

enum Control {
    Input(
        Entity<InputState>,
        #[allow(dead_code, reason = "ends with it")] Subscription,
    ),
    Code(
        Entity<EditorState>,
        #[allow(dead_code, reason = "ends with it")] Subscription,
    ),
}

struct Suggestions {
    field: SharedString,
    items: Vec<SharedString>,
    selected: usize,
}

/// The user changed a field.
pub struct FormChanged(pub SharedString);

pub struct Form<M: 'static> {
    pub model: M,
    fields_of: fn(&M) -> Vec<Field<M>>,
    fields: Vec<Field<M>>,
    controls: HashMap<SharedString, Control>,
    suggestions: Option<Suggestions>,
    /// What stands in it isn't touched, even if the model would write it in
    /// another way.
    typing: Option<SharedString>,
    /// While what is in it is being saved, nothing can be changed.
    locked: bool,
}

impl<M: 'static> EventEmitter<FormChanged> for Form<M> {}

impl<M: 'static> Form<M> {
    pub fn new(
        model: M,
        fields_of: fn(&M) -> Vec<Field<M>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            model,
            fields_of,
            fields: Vec::new(),
            controls: HashMap::new(),
            suggestions: None,
            typing: None,
            locked: false,
        };
        this.refresh(window, cx);
        this
    }

    #[cfg(test)]
    pub fn fields(&self) -> &[Field<M>] {
        &self.fields
    }

    /// Shows the model as it is now. Call it after changing that by hand.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fields = (self.fields_of)(&self.model);
        let there: Vec<_> = self.fields.iter().map(|field| field.id.clone()).collect();
        self.controls.retain(|id, _| there.contains(id));
        for field in &self.fields {
            let id = field.id.clone();
            match &field.kind {
                Kind::Text {
                    get, placeholder, ..
                } => {
                    let text = get(&self.model);
                    if let Some(Control::Input(input, _)) = self.controls.get(&id) {
                        let typing = self.typing.as_ref() == Some(&id);
                        if !typing && input.read(cx).value() != text {
                            input.update(cx, |input, cx| input.set_value(text, window, cx));
                        }
                        continue;
                    }
                    let input = cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(*placeholder)
                            .default_value(text)
                    });
                    let name = id.clone();
                    let events =
                        cx.subscribe_in(&input, window, move |this, input, event, window, cx| {
                            match event {
                                InputEvent::Change => {
                                    let text = input.read(cx).value().to_string();
                                    let is_typing = input.focus_handle(cx).is_focused(window);
                                    this.typed(&name, text, is_typing, window, cx);
                                }
                                InputEvent::Blur => {
                                    if this.suggestions.as_ref().is_some_and(|s| s.field == name) {
                                        this.suggestions = None;
                                    }
                                    this.refresh(window, cx);
                                }
                                _ => {}
                            }
                        });
                    self.controls.insert(id, Control::Input(input, events));
                }
                Kind::Code { get, scope, .. } => {
                    let text = get(&self.model);
                    if let Some(Control::Code(editor, _)) = self.controls.get(&id) {
                        let typing = self.typing.as_ref() == Some(&id);
                        if !typing && editor.read(cx).value() != text {
                            editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
                        }
                        continue;
                    }
                    let (form, scope) = (cx.weak_entity(), scope.clone());
                    let provider = completion::Provider::new(move |cx| {
                        form.read_with(cx, |form, cx| scope(&form.model, cx)).ok()
                    });
                    let editor = cx.new(|cx| {
                        let mut editor = EditorState::new(window, cx)
                            .language("sql")
                            .line_number(false)
                            .default_value(text);
                        provider.attach(&mut editor);
                        editor
                    });
                    let name = id.clone();
                    let events =
                        cx.subscribe_in(&editor, window, move |this, editor, event, window, cx| {
                            match event {
                                InputEvent::Change => {
                                    let text = editor.read(cx).value().to_string();
                                    this.typed(&name, text, false, window, cx);
                                }
                                InputEvent::Blur => this.refresh(window, cx),
                                _ => {}
                            }
                        });
                    self.controls.insert(id, Control::Code(editor, events));
                }
                _ => {}
            }
        }
        cx.notify();
    }

    fn field(&self, id: &str) -> Option<&Field<M>> {
        self.fields.iter().find(|field| field.id == id)
    }

    fn typed(
        &mut self,
        id: &SharedString,
        text: String,
        is_typing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Field {
            kind: Kind::Text { get, set, .. } | Kind::Code { get, set, .. },
            ..
        }) = self.field(id)
        else {
            return;
        };
        // Set from here, not by the user.
        if get(&self.model) == text {
            return;
        }
        let set = set.clone();
        set(&mut self.model, text.clone());
        if is_typing {
            self.look_for(id, &text);
        }
        self.typing = Some(id.clone());
        self.changed(id, window, cx);
        self.typing = None;
    }

    fn look_for(&mut self, id: &SharedString, text: &str) {
        self.suggestions = None;
        let Some(Field {
            kind:
                Kind::Text {
                    suggest: Some(suggest),
                    ..
                },
            ..
        }) = self.field(id)
        else {
            return;
        };
        let items = matching(suggest(&self.model), text);
        // Nothing to add to what is there already.
        if !items.is_empty() && !(items.len() == 1 && items[0] == text) {
            self.suggestions = Some(Suggestions {
                field: id.clone(),
                items,
                selected: 0,
            });
        }
    }

    fn accept(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(found) = self.suggestions.take().filter(|_| !self.locked) else {
            return;
        };
        let (Some(text), Some(Control::Input(input, _))) =
            (found.items.get(ix), self.controls.get(&found.field))
        else {
            return;
        };
        // Its event changes the model.
        input.clone().update(cx, |input, cx| {
            input.set_value(text.clone(), window, cx);
            let end = text.len();
            input.set_selected_range(end..end, cx);
        });
        let (id, text) = (found.field, text.to_string());
        self.typed(&id, text, false, window, cx);
        cx.notify();
    }

    fn changed(&mut self, id: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(window, cx);
        cx.emit(FormChanged(id.clone()));
    }

    pub fn lock(&mut self, locked: bool, cx: &mut Context<Self>) {
        if self.locked != locked {
            self.locked = locked;
            cx.notify();
        }
    }

    /// Changes the model as if the user had done it.
    pub fn change(
        &mut self,
        id: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut M),
    ) {
        if self.locked {
            return;
        }
        act(&mut self.model);
        self.suggestions = None;
        self.changed(&id.into(), window, cx);
    }

    /// Sets a checkbox as a click would.
    pub fn set_flag(&mut self, id: &str, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(Field {
            kind: Kind::Flag { set, .. },
            ..
        }) = self.field(id)
        {
            let set = set.clone();
            self.change(id.to_owned(), window, cx, |model| set(model, on));
        }
    }

    pub fn focus(&self, id: &str, window: &mut Window, cx: &mut App) {
        match self.controls.get(id) {
            Some(Control::Input(input, _)) => input.update(cx, |input, cx| {
                input.focus(window, cx);
                let end = input.value().len();
                input.set_selected_range(0..end, cx);
            }),
            Some(Control::Code(editor, _)) => {
                editor.update(cx, |editor, cx| editor.focus(window, cx));
            }
            None => {}
        }
    }

    /// The first field that takes text.
    pub fn focus_first(&self, window: &mut Window, cx: &mut App) {
        let first = self
            .fields
            .iter()
            .find(|f| self.controls.contains_key(&f.id));
        if let Some(first) = first {
            self.focus(&first.id.clone(), window, cx);
        }
    }

    fn act(&mut self, id: SharedString, act: &Act<M>, window: &mut Window, cx: &mut Context<Self>) {
        let before: Vec<_> = self.controls.keys().cloned().collect();
        let act = act.clone();
        self.change(id, window, cx, |model| act(model));
        // What one types next belongs into the new field, if there is one.
        let mut fields = self.fields.iter().map(|field| &field.id);
        let added = fields.find(|id| self.controls.contains_key(*id) && !before.contains(id));
        if let Some(added) = added.cloned() {
            self.focus(&added, window, cx);
        }
    }

    /// One field without its label, to stand anywhere.
    pub fn control(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some(field) = self.field(id) else {
            return div().into_any_element();
        };
        let id = field.id.clone();
        let label = match field.label.is_empty() {
            true => id.clone(),
            false => field.label.clone(),
        };
        let control = match (&field.kind, self.controls.get(&id)) {
            (Kind::Text { mono, .. }, Some(Control::Input(input, _))) => {
                let font = cx.theme().mono_font_family.clone();
                div()
                    .relative()
                    .w_full()
                    .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(1, cx)))
                    .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(-1, cx)))
                    .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                        if let Some(found) = &this.suggestions {
                            let ix = found.selected;
                            cx.stop_propagation();
                            this.accept(ix, window, cx);
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                        if this.suggestions.take().is_some() {
                            cx.stop_propagation();
                            cx.notify();
                        }
                    }))
                    .child(
                        Input::new(input)
                            .small()
                            .readonly(self.locked)
                            .aria_label(label)
                            .when(*mono, |input| input.font_family(font)),
                    )
                    .children(self.popup(&id, cx))
                    .into_any_element()
            }
            (Kind::Code { lines, .. }, Some(Control::Code(editor, _))) => div()
                .w_full()
                .border_1()
                .border_color(cx.theme().input)
                .rounded(cx.theme().radius)
                .overflow_hidden()
                .child(
                    Editor::new(editor)
                        .h(px(lines * 20. + 10.))
                        .bordered(false)
                        .readonly(self.locked)
                        .aria_label(label),
                )
                .into_any_element(),
            (Kind::Flag { get, set }, _) => {
                let set = set.clone();
                Checkbox::new(id.clone())
                    .accessibility_label(label)
                    .checked(get(&self.model))
                    .on_click(cx.listener(move |this, checked: &bool, window, cx| {
                        let (set, checked) = (set.clone(), *checked);
                        this.change(id.clone(), window, cx, |model| set(model, checked));
                    }))
                    .into_any_element()
            }
            (Kind::Choice { get, set, options }, _) => {
                let current = get(&self.model);
                let options = options(&self.model);
                let shown = options.iter().find(|(value, _)| *value == current);
                let shown = shown.map_or(current.clone().into(), |(_, title)| title.clone());
                let (this, set) = (cx.weak_entity(), set.clone());
                Button::new(id.clone())
                    .label(shown)
                    .accessibility_label(label)
                    .small()
                    .outline()
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        let many = options.len() > 12;
                        let menu = menu.when(many, |menu| menu.scrollable(true).max_h(px(320.)));
                        options.iter().cloned().fold(menu, |menu, (value, title)| {
                            let (this, set, id) = (this.clone(), set.clone(), id.clone());
                            let checked = value == current;
                            menu.item(PopupMenuItem::new(title).checked(checked).on_click(
                                move |_, window, cx| {
                                    let value = value.clone();
                                    let _ = this.update(cx, |this, cx| {
                                        this.change(id.clone(), window, cx, |m| set(m, value));
                                    });
                                },
                            ))
                        })
                    })
                    .into_any_element()
            }
            (Kind::List { get, set, options }, _) => self.list(&id, get, set, options, cx),
            (Kind::Button { icon, act }, _) => {
                let act = act.clone();
                let button = Button::new(id.clone())
                    .label(field.label.clone())
                    .icon(*icon)
                    .small()
                    .ghost()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act(id.clone(), &act, window, cx);
                    }));
                h_flex().child(button).into_any_element()
            }
            (Kind::Note(text), _) => div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(text.clone())
                .into_any_element(),
            _ => div().into_any_element(),
        };
        if field.actions.is_empty() {
            return control;
        }
        let buttons = field.actions.iter().map(|(icon, title, act)| {
            let (act, id) = (act.clone(), field.id.clone());
            Button::new(SharedString::from(format!("{title} {id}")))
                .icon(*icon)
                .xsmall()
                .ghost()
                .tooltip(*title)
                .accessibility_label(*title)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act(id.clone(), &act, window, cx);
                }))
        });
        h_flex()
            .w_full()
            .gap_1()
            .child(div().flex_1().min_w_0().child(control))
            .children(buttons.collect::<Vec<_>>())
            .into_any_element()
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        if let Some(found) = &mut self.suggestions {
            let count = found.items.len() as isize;
            found.selected = (found.selected as isize + by).rem_euclid(count) as usize;
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn popup(&self, id: &SharedString, cx: &mut Context<Self>) -> Option<AnyElement> {
        let found = self.suggestions.as_ref().filter(|s| s.field == *id)?;
        let theme = cx.theme();
        let (active, hover) = (theme.list_active, theme.list_hover);
        let items = found.items.iter().enumerate().map(|(ix, item)| {
            div()
                .id(("suggestion", ix))
                .px_2()
                .py_0p5()
                .text_sm()
                .truncate()
                .when(ix == found.selected, |this| this.bg(active))
                .hover(|this| this.bg(hover))
                .child(item.clone())
                // Before the input loses the focus.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        this.accept(ix, window, cx);
                    }),
                )
        });
        let list = v_flex()
            .occlude()
            .min_w(px(180.))
            .max_w(px(420.))
            .mt_1()
            .py_1()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow_md()
            .children(items.collect::<Vec<_>>());
        // Above the dialog that the form may be in.
        let priority = base::layer_priority(base::POPUP_PRIORITY);
        let list = deferred(anchored().snap_to_window().child(list)).with_priority(priority);
        Some(
            div()
                .absolute()
                .top_full()
                .left_0()
                .child(list)
                .into_any_element(),
        )
    }

    fn list(
        &self,
        id: &SharedString,
        get: &Get<M, Vec<String>>,
        set: &Set<M, Vec<String>>,
        options: &Get<M, Vec<String>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chosen = get(&self.model);
        let left: Vec<_> = options(&self.model)
            .into_iter()
            .filter(|option| !chosen.contains(option) && !option.is_empty())
            .collect();
        let theme = cx.theme();
        let (chip, radius) = (theme.secondary, theme.radius);
        let chips = chosen.iter().enumerate().map(|(ix, name)| {
            let (set, id, mut rest) = (set.clone(), id.clone(), chosen.clone());
            rest.remove(ix);
            h_flex()
                .h(px(24.))
                .pl_2()
                .gap_0p5()
                .rounded(radius)
                .bg(chip)
                .text_sm()
                .child(name.clone())
                .child(
                    Button::new(("remove", ix))
                        .icon(IconName::X)
                        .xsmall()
                        .ghost()
                        .accessibility_label(format!("Remove {name}"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let (set, rest) = (set.clone(), rest.clone());
                            this.change(id.clone(), window, cx, |model| set(model, rest));
                        })),
                )
        });
        let chips: Vec<_> = chips.collect();
        let (this, set, id) = (cx.weak_entity(), set.clone(), id.clone());
        let add = Button::new(SharedString::from(format!("add {id}")))
            .icon(IconName::Plus)
            .small()
            .ghost()
            .accessibility_label("Add a column")
            .disabled(left.is_empty())
            .dropdown_menu(move |menu, _, _| {
                let menu = menu.scrollable(true).max_h(px(320.));
                left.iter().cloned().fold(menu, |menu, name| {
                    let (this, set, id) = (this.clone(), set.clone(), id.clone());
                    let mut all = chosen.clone();
                    all.push(name.clone());
                    menu.item(PopupMenuItem::new(name).on_click(move |_, window, cx| {
                        let all = all.clone();
                        let _ = this.update(cx, |this, cx| {
                            this.change(id.clone(), window, cx, |model| set(model, all));
                        });
                    }))
                })
            });
        h_flex()
            .flex_wrap()
            .gap_1()
            .children(chips)
            .child(add)
            .into_any_element()
    }

    /// All fields but `without`, each in a line with its label.
    pub fn rows(&self, without: &[&str], cx: &mut Context<Self>) -> Div {
        let mut lines: Vec<(&Field<M>, Vec<AnyElement>)> = Vec::new();
        for field in &self.fields {
            if without.contains(&field.id.as_ref()) {
                continue;
            }
            let control = self.control(&field.id, cx);
            match lines.last_mut() {
                Some((_, line)) if field.beside => line.push(control),
                _ => lines.push((field, vec![control])),
            }
        }
        let muted = cx.theme().muted_foreground;
        let lines = lines.into_iter().map(|(field, mut line)| {
            let is_flag = matches!(field.kind, Kind::Flag { .. });
            let label = match field.kind {
                Kind::Button { .. } => "".into(),
                _ => field.label.clone(),
            };
            let is_tall = matches!(field.kind, Kind::Code { .. } | Kind::List { .. });
            if is_flag && line.len() == 1 {
                // The text belongs next to the box.
                let id = field.id.clone();
                let Kind::Flag { get, set } = &field.kind else {
                    unreachable!("it was one just now")
                };
                let (checked, set) = (get(&self.model), set.clone());
                let text = div()
                    .id(SharedString::from(format!("text {id}")))
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .cursor_pointer()
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let set = set.clone();
                        this.change(id.clone(), window, cx, |model| set(model, !checked));
                    }));
                return h_flex()
                    .gap_2()
                    .pl(LABEL_WIDTH + px(8.))
                    .child(line.remove(0))
                    .child(text);
            }
            let stretch = line
                .into_iter()
                .map(|control| div().flex_1().min_w_0().child(control));
            h_flex()
                .gap_2()
                .when(is_tall, |line| line.items_start())
                .child(
                    div()
                        .w(LABEL_WIDTH)
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(muted)
                        .when(is_tall, |label| label.pt_1())
                        .child(label),
                )
                .children(stretch.collect::<Vec<_>>())
        });
        v_flex().gap_2().children(lines.collect::<Vec<_>>())
    }
}

impl<M: 'static> Render for Form<M> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rows(&[], cx)
    }
}

/// The best suggestions first: those that start with the text, then those
/// that have a word that does, then those that have it anywhere.
fn matching(items: Vec<SharedString>, text: &str) -> Vec<SharedString> {
    let wanted = text.trim().to_lowercase();
    let mut found: Vec<(u8, SharedString)> = items
        .into_iter()
        .filter_map(|item| {
            let name = item.to_lowercase();
            let at = name.find(&wanted)?;
            let rank = match at {
                0 => 0,
                _ if name[..at].ends_with(['.', ' ', '_']) => 1,
                _ => 2,
            };
            Some((rank, item))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.dedup();
    let found = found.into_iter().map(|(_, item)| item);
    found.take(SUGGESTED).collect()
}

#[cfg(test)]
mod tests {
    use super::matching;

    #[test]
    fn suggestions_start_with_the_best() {
        let items = [
            "shop.orders",
            "integer",
            "point",
            "shop.int_list",
            "INTERVAL",
        ];
        let items = items.map(Into::into).to_vec();
        let found = matching(items, "int");
        assert_eq!(found, ["integer", "INTERVAL", "shop.int_list", "point"]);
    }
}
