//! Picks objects to grant something on.

use std::{collections::HashSet, ops::Range, rc::Rc};

use gpui_kit::{
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{GrantKind, GrantObject};

use super::{
    super::server::Server,
    privileges::{Objects, Privileges},
};
use crate::ui;

struct Picker {
    server: Entity<Server>,
    kind: GrantKind,
    objects: Objects,
    shown: Vec<usize>,
    picked: HashSet<GrantObject>,
    search: Entity<InputState>,
    error: Option<SharedString>,
    reading: Option<Task<()>>,
}

pub fn open(
    server: &Entity<Server>,
    kind: Option<GrantKind>,
    privileges: WeakEntity<Privileges>,
    window: &mut Window,
    cx: &mut App,
) {
    let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
    let focused = search.clone();
    let picker = cx.new(|cx| {
        cx.subscribe(&search, |this: &mut Picker, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.arrange(cx);
            }
        })
        .detach();
        let mut picker = Picker {
            server: server.clone(),
            kind: kind.unwrap_or(GrantKind::Table),
            objects: Rc::default(),
            shown: Vec::new(),
            picked: HashSet::new(),
            search,
            error: None,
            reading: None,
        };
        picker.read(cx);
        picker
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let (picked, privileges) = (picker.clone(), privileges.clone());
        dialog
            .title("Grant on")
            .w(px(620.))
            .child(picker.clone())
            .footer(ui::dialog_footer("Add"))
            .on_ok(move |_, _, cx| {
                let mut objects: Vec<_> = picked.read(cx).picked.iter().cloned().collect();
                objects.sort();
                let _ = privileges.update(cx, |privileges, cx| privileges.add(objects, cx));
                true
            })
    });
    focused.update(cx, |input, cx| input.focus(window, cx));
    ui::hold_focus(window, cx);
}

impl Picker {
    fn read(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.server.read(cx).link().cloned() else {
            return;
        };
        let kind = self.kind;
        self.objects = Rc::default();
        self.arrange(cx);
        self.reading = Some(cx.spawn(async move |this, cx| {
            let objects = link.admin.grantable(&link.session, kind).await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match objects {
                    Ok(objects) => {
                        this.error = None;
                        this.objects = Rc::new(objects);
                    }
                    Err(error) => this.error = Some(error.message.into()),
                }
                this.arrange(cx);
            });
        }));
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().trim().to_lowercase();
        let objects = self.objects.iter().enumerate();
        let fits = |object: &GrantObject| object.title().to_lowercase().contains(&text);
        let shown = objects.filter(|(_, object)| fits(object));
        self.shown = shown.map(|(ix, _)| ix).collect();
        cx.notify();
    }

    fn toggle(&mut self, object: &GrantObject, cx: &mut Context<Self>) {
        if !self.picked.remove(object) {
            self.picked.insert(object.clone());
        }
        cx.notify();
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = self.kind;
        let kinds = self.server.read(cx).terms().roles;
        let this = cx.weak_entity();
        let rows = cx.processor(|this: &mut Self, range: Range<usize>, _, cx| {
            let rows = range.filter_map(|place| {
                let ix = *this.shown.get(place)?;
                let object = this.objects.get(ix)?.clone();
                let is_picked = this.picked.contains(&object);
                let title = object.title();
                Some(
                    h_flex()
                        .id(ix)
                        .w_full()
                        .h(px(28.))
                        .px_2()
                        .gap_2()
                        .text_sm()
                        .hover(|this| this.bg(cx.theme().list_hover))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle(&object, cx)))
                        .child(Checkbox::new(("picked", ix)).checked(is_picked))
                        .child(div().min_w_0().truncate().child(title)),
                )
            });
            rows.collect::<Vec<_>>()
        });
        let all = self.shown.len();
        let theme = cx.theme();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("kind")
                            .label(kinds.name_of(kind))
                            .outline()
                            .dropdown_caret(true)
                            .dropdown_menu(move |mut menu, _, _| {
                                for (other, name) in kinds.kinds.iter().copied() {
                                    let this = this.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(name).checked(other == kind).on_click(
                                            move |_, _, cx| {
                                                let _ = this.update(cx, |this, cx| {
                                                    this.kind = other;
                                                    this.read(cx);
                                                });
                                            },
                                        ),
                                    );
                                }
                                menu.scrollable(true)
                            }),
                    )
                    .child(
                        div().flex_1().child(
                            Input::new(&self.search)
                                .cleanable(true)
                                .aria_label("Filter objects"),
                        ),
                    ),
            )
            .when(kind.is_future(), |this| {
                this.child(div().text_sm().text_color(theme.muted_foreground).child(
                    "These are default privileges: they apply to what somebody creates \
                             from now on, and not to what is there.",
                ))
            })
            .child(
                div()
                    .h(px(320.))
                    .border_1()
                    .border_color(theme.border)
                    .rounded(theme.radius)
                    .overflow_hidden()
                    .map(|this| match (&self.error, self.reading.is_some()) {
                        (_, true) => this.p_4().child(Spinner::new().small()),
                        (Some(error), _) => {
                            this.p_4().text_color(theme.danger).child(error.clone())
                        }
                        (None, _) if all == 0 => this
                            .p_4()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Nothing of this kind."),
                        _ => this.child(uniform_list("objects", all, rows).size_full()),
                    }),
            )
            .child(
                h_flex()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(ui::count(
                        self.picked.len(),
                        "object picked",
                        "objects picked",
                    ))
                    .child(div().flex_1())
                    .child(
                        Button::new("pick-all")
                            .label(format!("Pick all {}", ui::grouped(all)))
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                let shown = this.shown.iter();
                                let objects = shown.map(|ix| this.objects[*ix].clone());
                                this.picked.extend(objects);
                                cx.notify();
                            })),
                    ),
            )
    }
}
