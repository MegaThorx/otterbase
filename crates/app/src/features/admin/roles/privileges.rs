use std::{ops::Range, rc::Rc};

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{
    Grant, GrantAction, GrantChange, GrantKind, GrantObject, Grantee, Grants,
};

use super::{
    super::{actions::change, server::Server},
    add,
};
use crate::{state::notices, ui};

/// An object with what a role may do, now and after the changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub object: GrantObject,
    now: Vec<(String, bool)>,
    wanted: Vec<(String, bool)>,
    is_owner: bool,
}

impl Line {
    fn new(grant: Grant) -> Self {
        Self {
            object: grant.object,
            now: grant.privileges.clone(),
            wanted: grant.privileges,
            is_owner: grant.is_owner,
        }
    }

    /// One that nothing is granted on yet.
    pub fn empty(object: GrantObject) -> Self {
        Self {
            object,
            now: Vec::new(),
            wanted: Vec::new(),
            is_owner: false,
        }
    }

    /// Whether it is granted, and whether the role may pass it on.
    fn state(all: &[(String, bool)], privilege: &str) -> Option<bool> {
        let found = all.iter().find(|(name, _)| name == privilege);
        found.map(|(_, may_pass_on)| *may_pass_on)
    }

    fn set(&mut self, privilege: &str, wanted: Option<bool>) {
        self.wanted.retain(|(name, _)| name != privilege);
        if let Some(may_pass_on) = wanted {
            self.wanted.push((privilege.to_owned(), may_pass_on));
        }
    }

    fn is_changed(&self) -> bool {
        self.changes().next().is_some()
    }

    /// The steps from what is to what is wanted.
    fn changes(&self) -> impl Iterator<Item = GrantChange> {
        let names = self.now.iter().chain(&self.wanted).map(|(name, _)| name);
        let mut known = Vec::new();
        let mut changes = Vec::new();
        for name in names {
            if known.contains(&name) {
                continue;
            }
            known.push(name);
            let now = Self::state(&self.now, name);
            let action = match (now, Self::state(&self.wanted, name)) {
                (Some(_), None) => GrantAction::Revoke,
                (Some(true), Some(false)) => GrantAction::RevokeOption,
                (None, Some(false)) => GrantAction::Grant,
                (None | Some(false), Some(true)) => GrantAction::GrantWithOption,
                _ => continue,
            };
            changes.push(GrantChange {
                object: self.object.clone(),
                privilege: name.clone(),
                action,
            });
        }
        changes.into_iter()
    }
}

/// What one role may do, to look at and to change.
pub struct Privileges {
    server: Entity<Server>,
    grantee: Option<Grantee>,
    lines: Vec<Line>,
    is_cut: bool,
    /// Stays on top while the user goes through the roles.
    pinned: Option<GrantObject>,
    /// The places of those that fit the filters.
    shown: Vec<usize>,
    kind: Option<GrantKind>,
    /// Owners may do everything anyway, so these lines are mostly noise.
    shows_owned: bool,
    search: Entity<InputState>,
    error: Option<SharedString>,
    reading: Option<Task<()>>,
    is_applying: bool,
}

impl Privileges {
    pub fn new(server: Entity<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.arrange(cx);
            }
        })
        .detach();
        Self {
            server,
            grantee: None,
            lines: Vec::new(),
            is_cut: false,
            pinned: None,
            shown: Vec::new(),
            kind: None,
            shows_owned: false,
            search,
            error: None,
            reading: None,
            is_applying: false,
        }
    }

    pub fn pin(&mut self, object: GrantObject, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.add(vec![object.clone()], cx);
        self.pinned = Some(object);
        self.arrange(cx);
    }

    fn unpin(&mut self, cx: &mut Context<Self>) {
        self.pinned = None;
        self.lines
            .retain(|line| !line.now.is_empty() || line.is_changed());
        self.arrange(cx);
    }

    #[cfg(test)]
    pub fn grantee(&self) -> Option<&Grantee> {
        self.grantee.as_ref()
    }

    #[cfg(test)]
    pub fn first(&self) -> Option<&GrantObject> {
        let line = self.lines.get(*self.shown.first()?)?;
        Some(&line.object)
    }

    pub fn has_changes(&self) -> bool {
        self.lines.iter().any(Line::is_changed)
    }

    /// Reads those of a role. Changes to those of the same one stay.
    pub fn show(&mut self, grantee: Option<Grantee>, cx: &mut Context<Self>) {
        if self.grantee != grantee {
            self.grantee = grantee;
            self.lines.clear();
            self.refresh(cx);
        }
    }

    /// Reads them again, which forgets changes that aren't applied.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let (Some(link), Some(grantee)) =
            (self.server.read(cx).link().cloned(), self.grantee.clone())
        else {
            return;
        };
        self.reading = Some(cx.spawn(async move |this, cx| {
            let grants = link.admin.grants(&link.session, &grantee).await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                match grants {
                    Ok(Grants { grants, is_cut }) => {
                        this.lines = grants.into_iter().map(Line::new).collect();
                        this.is_cut = is_cut;
                        this.error = None;
                        if let Some(object) = this.pinned.clone() {
                            this.add(vec![object], cx);
                        }
                    }
                    Err(error) => this.error = Some(error.message.into()),
                }
                this.arrange(cx);
            });
        }));
        self.arrange(cx);
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().trim().to_lowercase();
        let fits = |line: &Line| {
            if self.pinned.as_ref() == Some(&line.object) {
                return true;
            }
            self.kind.is_none_or(|kind| kind == line.object.kind)
                && (self.shows_owned || !line.is_owner || line.is_changed())
                && line.object.title().to_lowercase().contains(&text)
        };
        let lines = self.lines.iter().enumerate();
        self.shown = lines
            .filter(|(_, line)| fits(line))
            .map(|(ix, _)| ix)
            .collect();
        cx.notify();
    }

    /// Puts objects at the top, to grant something on them.
    pub fn add(&mut self, objects: Vec<GrantObject>, cx: &mut Context<Self>) {
        for object in objects.into_iter().rev() {
            let known = self.lines.iter().position(|line| line.object == object);
            let line = known.map(|ix| self.lines.remove(ix));
            self.lines
                .insert(0, line.unwrap_or_else(|| Line::empty(object)));
        }
        self.kind = None;
        self.arrange(cx);
    }

    fn statements(&self, cx: &App) -> Vec<String> {
        let (Some(link), Some(grantee)) = (self.server.read(cx).link(), &self.grantee) else {
            return Vec::new();
        };
        let changes: Vec<_> = self.lines.iter().flat_map(Line::changes).collect();
        link.admin.change_grants(grantee, &changes)
    }

    pub fn apply(&mut self, cx: &mut Context<Self>) {
        let statements = self.statements(cx);
        let Some(link) = self.server.read(cx).link().cloned() else {
            return;
        };
        self.is_applying = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = change(&link.connection, &statements, cx).await;
            let _ = this.update(cx, |this, cx| {
                this.is_applying = false;
                match result {
                    Ok(Some(_)) => this.refresh(cx),
                    Ok(None) => {}
                    Err(error) => {
                        notices::error("The privileges weren't changed", error.to_string(), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle(
        &mut self,
        ix: usize,
        privilege: &'static str,
        wants_option: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(line) = self.lines.get_mut(ix) else {
            return;
        };
        let wanted = match (Line::state(&line.wanted, privilege), wants_option) {
            (None, option) => Some(option),
            (Some(_), false) => None,
            (Some(option), true) => Some(!option),
        };
        line.set(privilege, wanted);
        cx.notify();
    }

    fn row(&self, place: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ix = *self.shown.get(place)?;
        let line = self.lines.get(ix)?;
        let link = self.server.read(cx).link()?;
        let theme = cx.theme();
        let all = link
            .admin
            .privileges(link.connection.server(), line.object.kind);
        let has_all = all
            .iter()
            .all(|name| Line::state(&line.wanted, name).is_some());
        let is_public = self.grantee == Some(Grantee::Everyone);
        let chips = all.iter().map(|privilege| {
            let now = Line::state(&line.now, privilege);
            let wanted = Line::state(&line.wanted, privilege);
            let is_changed = now != wanted;
            let color = match (is_changed, wanted) {
                (true, None) => theme.danger,
                (true, Some(_)) => theme.success,
                _ => theme.foreground,
            };
            let name = privilege.to_lowercase();
            let label = match wanted {
                Some(true) => format!("{name} +"),
                _ => name,
            };
            let hint = match (wanted, is_public) {
                (None, true) => "Click to grant",
                (None, false) => "Click to grant, right-click to let the role pass it on",
                (Some(_), true) => "Click to revoke",
                (Some(true), false) => {
                    "May pass it on. Click to revoke, right-click to only take that away"
                }
                (Some(false), false) => "Click to revoke, right-click to let the role pass it on",
            };
            div()
                .id(SharedString::from(format!("{ix}-{privilege}")))
                .px_1p5()
                .py_0p5()
                .flex_shrink_0()
                .rounded(theme.radius)
                .border_1()
                .text_xs()
                .cursor_pointer()
                .map(|this| match wanted.is_some() {
                    true => this
                        .bg(color.opacity(0.14))
                        .border_color(color.opacity(0.5)),
                    false => this
                        .border_color(match is_changed {
                            true => color.opacity(0.5),
                            false => theme.border,
                        })
                        .text_color(match is_changed {
                            true => color,
                            false => theme.muted_foreground.opacity(0.7),
                        }),
                })
                .when(is_changed && wanted.is_none(), |this| this.line_through())
                .child(label)
                .role(Role::CheckBox)
                .aria_label(SharedString::from(format!(
                    "{privilege} on {}",
                    line.object.title()
                )))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle(ix, privilege, false, cx);
                }))
                .when(!is_public, |this| {
                    this.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| this.toggle(ix, privilege, true, cx)),
                    )
                })
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(hint).build(window, cx)
                })
        });
        let chips: Vec<_> = chips.collect();
        Some(
            h_flex()
                .w_full()
                .h(px(34.))
                .px_3()
                .gap_3()
                .text_sm()
                .border_b_1()
                .border_color(theme.border.opacity(0.5))
                .hover(|this| this.bg(theme.list_hover))
                .child(
                    div()
                        .w(px(110.))
                        .flex_shrink_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(line.object.kind.name()),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(px(90.))
                        .gap_2()
                        .child(div().min_w_0().truncate().child(line.object.title()))
                        .when(line.is_owner, |this| {
                            this.child(
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("owner"),
                            )
                        }),
                )
                .child(
                    // As wide as all those of a table, so that they stand in columns.
                    h_flex()
                        .id(("privileges", ix))
                        .w(px(500.))
                        .min_w_0()
                        .gap_1()
                        .overflow_x_scroll()
                        .children(chips),
                )
                .when(all.len() > 1, |this| {
                    this.child(
                        Button::new(("all", ix))
                            .label(if has_all { "none" } else { "all" })
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(line) = this.lines.get_mut(ix) {
                                    for name in all {
                                        let kept = Line::state(&line.wanted, name);
                                        let wanted = Some(kept.unwrap_or_default());
                                        line.set(name, wanted.filter(|_| !has_all));
                                    }
                                }
                                cx.notify();
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let kind = self.kind;
        let this = cx.weak_entity();
        let owned = self.lines.iter().filter(|line| line.is_owner).count();
        h_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .child(
                div().w(px(240.)).child(
                    Input::new(&self.search)
                        .small()
                        .cleanable(true)
                        .aria_label("Filter privileges"),
                ),
            )
            .child(
                Button::new("kind")
                    .label(kind.map_or("All kinds", GrantKind::name))
                    .small()
                    .ghost()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        let kinds = GrantKind::ALL.into_iter().map(Some);
                        for other in std::iter::once(None).chain(kinds) {
                            let this = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(other.map_or("All kinds", GrantKind::name))
                                    .checked(other == kind)
                                    .on_click(move |_, _, cx| {
                                        let _ = this.update(cx, |this, cx| {
                                            this.kind = other;
                                            this.arrange(cx);
                                        });
                                    }),
                            );
                        }
                        menu.scrollable(true)
                    }),
            )
            .when(owned > 0, |this| {
                this.child(
                    Button::new("owned")
                        .label(format!("Also {} it owns", ui::grouped(owned)))
                        .small()
                        .ghost()
                        .selected(self.shows_owned)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shows_owned = !this.shows_owned;
                            this.arrange(cx);
                        })),
                )
            })
            .when(self.reading.is_some(), |this| {
                this.child(Spinner::new().small())
            })
            .child(div().flex_1())
            .child(
                Button::new("add")
                    .icon(IconName::Plus)
                    .label("Grant on…")
                    .small()
                    .outline()
                    .on_click(cx.listener(|this, _, window, cx| {
                        let view = cx.weak_entity();
                        add::open(&this.server, this.kind, view, window, cx);
                    })),
            )
    }

    /// The SQL of the changes, and the buttons to run or forget it.
    fn preview(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let statements = self.statements(cx);
        let count = ui::count(statements.len(), "statement", "statements");
        v_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(ui::code_block((statements.join(";\n") + ";").into(), cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{count}, in one transaction")),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("discard")
                            .label("Discard")
                            .small()
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                for line in &mut this.lines {
                                    line.wanted = line.now.clone();
                                }
                                this.lines.retain(|line| !line.now.is_empty());
                                this.arrange(cx);
                            })),
                    )
                    .child(
                        Button::new("apply")
                            .label("Apply")
                            .small()
                            .primary()
                            .loading(self.is_applying)
                            .disabled(self.is_applying)
                            .on_click(cx.listener(|this, _, _, cx| this.apply(cx))),
                    ),
            )
    }
}

impl Render for Privileges {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = cx.processor(|this: &mut Self, range: Range<usize>, _, cx| {
            range.filter_map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
        });
        let is_empty = self.shown.is_empty();
        let message = match (self.lines.is_empty(), self.reading.is_some()) {
            (_, true) => "",
            (true, _) => {
                "Nothing is granted to this role itself. It may still have privileges \
                          through its groups, and those that everyone has."
            }
            (false, _) if self.lines.iter().all(|line| line.is_owner) => {
                "This role only has what it owns."
            }
            (false, _) => "Nothing fits the filter.",
        };
        let list = uniform_list("privileges", self.shown.len(), rows).size_full();
        v_flex()
            .size_full()
            .children(self.error.clone().map(|error| ui::banner(error, true, cx)))
            .when(self.is_cut, |this| {
                let text = format!(
                    "Only the first {} objects are listed.",
                    ui::grouped(self.lines.len())
                );
                this.child(ui::banner(text, false, cx))
            })
            .children(self.pinned.as_ref().map(|object| {
                h_flex()
                    .flex_shrink_0()
                    .px_3()
                    .pt_2()
                    .gap_2()
                    .text_sm()
                    .child(format!(
                        "Pick a role on the left to change what it may do with {}.",
                        object.title()
                    ))
                    .child(
                        Button::new("unpin")
                            .label("Done")
                            .xsmall()
                            .outline()
                            .on_click(cx.listener(|this, _, _, cx| this.unpin(cx))),
                    )
            }))
            .child(self.toolbar(cx))
            .child(div().flex_1().min_h_0().map(|this| {
                match is_empty {
                    false => this.child(list),
                    true => this.child(
                        div()
                            .p_6()
                            .text_sm()
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child(message),
                    ),
                }
            }))
            .when(self.has_changes(), |this| this.child(self.preview(cx)))
    }
}

/// Shared with the dialog that adds objects.
pub type Objects = Rc<Vec<GrantObject>>;

#[cfg(test)]
mod tests {
    use otterbase_core::{
        admin::{GrantAction, GrantKind, GrantObject},
        catalog::ObjectName,
    };

    // GPUI has a `test` of its own, so not everything.
    use super::Line;

    #[test]
    fn only_differences_are_changes() {
        let mut line = Line::empty(GrantObject {
            kind: GrantKind::Table,
            name: ObjectName::new("s", "t"),
            detail: None,
        });
        assert!(!line.is_changed());
        line.now = vec![("SELECT".into(), true), ("INSERT".into(), false)];
        line.wanted = line.now.clone();
        line.set("SELECT", Some(false));
        line.set("INSERT", None);
        line.set("UPDATE", Some(true));
        line.set("DELETE", Some(false));
        line.set("DELETE", None);
        let changes: Vec<_> = line
            .changes()
            .map(|change| (change.privilege, change.action))
            .collect();
        assert_eq!(
            changes,
            [
                ("SELECT".to_owned(), GrantAction::RevokeOption),
                ("INSERT".to_owned(), GrantAction::Revoke),
                ("UPDATE".to_owned(), GrantAction::GrantWithOption),
            ]
        );
        line.set("SELECT", Some(true));
        line.set("INSERT", Some(false));
        line.set("UPDATE", None);
        assert!(!line.is_changed());
    }
}
