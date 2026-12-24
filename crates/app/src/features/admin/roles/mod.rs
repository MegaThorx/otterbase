//! Who may log in, and who may do what.

mod add;
mod form;
mod privileges;

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        tag::Tag,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::admin::{
    GrantObject, Grantee, Membership, PasswordState, RoleDetails, Roles, Tie,
};

use self::privileges::Privileges;
use super::{actions::Question, poll::Poll, server::Server};
use crate::{state::notices, ui};

pub struct RolesView {
    server: Entity<Server>,
    poll: Poll,
    pub roles: Rc<Roles>,
    /// The names in the list that fit the search.
    shown: Vec<Grantee>,
    selected: Option<Grantee>,
    search: Entity<InputState>,
    shows_system: bool,
    pub privileges: Entity<Privileges>,
    /// Kept here, as the shell asks for it while others are being updated.
    privileges_changed: bool,
    /// Reads what keeps a role from being dropped.
    dropping: Option<Task<()>>,
}

impl RolesView {
    pub fn new(server: Entity<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter"));
        cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.arrange(cx);
            }
        })
        .detach();
        let privileges = cx.new(|cx| Privileges::new(server.clone(), window, cx));
        cx.observe(&privileges, |this, privileges, cx| {
            this.privileges_changed = privileges.read(cx).has_changes();
            cx.notify();
        })
        .detach();
        Self {
            server,
            poll: Poll::default(),
            roles: Rc::default(),
            shown: Vec::new(),
            selected: None,
            search,
            shows_system: false,
            privileges,
            privileges_changed: false,
            dropping: None,
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.poll.restart();
        self.privileges.update(cx, Privileges::refresh);
        cx.notify();
    }

    /// What closing the tab would lose.
    pub fn unsaved(&self) -> Option<SharedString> {
        self.privileges_changed
            .then(|| "There are changed privileges that aren't applied yet.".into())
    }

    fn got(&mut self, roles: Roles, cx: &mut Context<Self>) {
        let is_gone = |selected: &Grantee| match selected {
            Grantee::Role(name) => !roles.roles.iter().any(|role| role.name == *name),
            Grantee::Everyone => false,
        };
        if self.selected.as_ref().is_none_or(is_gone) {
            self.selected = Some(Grantee::Role(roles.current.clone()));
        }
        self.roles = Rc::new(roles);
        let selected = self.selected.clone();
        self.privileges
            .update(cx, |privileges, cx| privileges.show(selected, cx));
        self.arrange(cx);
    }

    fn arrange(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().trim().to_lowercase();
        let fits = |role: &&RoleDetails| {
            role.name.to_lowercase().contains(&text) && (self.shows_system || !role.is_system)
        };
        let roles = self.roles.roles.iter().filter(fits);
        let has_everyone = self.server.read(cx).terms().roles.has_everyone;
        self.shown = roles
            .map(|role| Grantee::Role(role.name.clone()))
            .chain(
                (has_everyone && "everyone (public)".contains(&text)).then_some(Grantee::Everyone),
            )
            .collect();
        cx.notify();
    }

    fn role(&self) -> Option<&RoleDetails> {
        match self.selected.as_ref()? {
            Grantee::Role(name) => self.roles.roles.iter().find(|role| role.name == *name),
            Grantee::Everyone => None,
        }
    }

    /// Puts an object first, whichever role is selected.
    pub fn show_object(
        &mut self,
        object: GrantObject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.privileges
            .update(cx, |privileges, cx| privileges.pin(object, window, cx));
    }

    pub fn select(&mut self, grantee: Grantee, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(&grantee) {
            return;
        }
        let this = cx.weak_entity();
        let go = move |_: &mut Window, cx: &mut App| {
            let grantee = grantee.clone();
            let _ = this.update(cx, |this, cx| {
                this.selected = Some(grantee.clone());
                this.privileges
                    .update(cx, |privileges, cx| privileges.show(Some(grantee), cx));
                cx.notify();
            });
        };
        if !self.privileges_changed {
            window.defer(cx, go);
            return;
        }
        let question = Question {
            title: "Discard the changed privileges?".into(),
            text: "They aren't applied yet.".into(),
            code: None,
            yes: "Discard",
        };
        question.ask(self.server.read(cx).id, go, window, cx);
    }

    pub fn edit(&self, is_new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let role = if is_new { None } else { self.role().cloned() };
        let view = cx.weak_entity();
        let done = move |name: String, cx: &mut App| {
            let _ = view.update(cx, |this, cx| {
                this.selected = Some(Grantee::Role(name));
                this.refresh(cx);
            });
        };
        form::open(&self.server, self.roles.clone(), role, done, window, cx);
    }

    /// Finds out what depends on the role, and asks then.
    fn drop_role(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(role), Some(link)) = (self.role(), self.server.read(cx).link()) else {
            return;
        };
        let (name, link) = (role.name.clone(), link.clone());
        let window = window.window_handle();
        self.dropping = Some(cx.spawn(async move |this, cx| {
            let ties = link.admin.role_ties(&link.session, &name).await;
            let _ = cx.update_window(window, |_, window, cx| {
                let _ = this.update(cx, |this, cx| match ties {
                    Ok(ties) => this.confirm_drop(name, ties, window, cx),
                    Err(error) => notices::error("Can't drop this role", error.message, cx),
                });
            });
        }));
    }

    fn confirm_drop(
        &mut self,
        name: String,
        ties: Vec<Tie>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.weak_entity();
        let done = move |cx: &mut App| {
            let _ = view.update(cx, |this, cx| {
                this.selected = None;
                this.refresh(cx);
            });
        };
        form::confirm_drop(
            &self.server,
            self.roles.clone(),
            name,
            ties,
            done,
            window,
            cx,
        );
    }

    fn row(&self, ix: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let grantee = self.shown.get(ix)?.clone();
        let theme = cx.theme();
        let role = match &grantee {
            Grantee::Role(name) => self.roles.roles.iter().find(|role| role.name == *name),
            Grantee::Everyone => None,
        };
        let (icon, name) = match (&grantee, role) {
            (Grantee::Everyone, _) => (IconName::Globe, "Everyone (public)".to_owned()),
            (Grantee::Role(name), Some(role)) if role.can_login => (IconName::User, name.clone()),
            (Grantee::Role(name), _) => (IconName::Users, name.clone()),
        };
        let is_selected = self.selected.as_ref() == Some(&grantee);
        let is_own = role.is_some_and(|role| role.name == self.roles.current);
        Some(
            h_flex()
                .id(ix)
                .w_full()
                .h(px(28.))
                .px_3()
                .gap_2()
                .text_sm()
                .role(Role::ListItem)
                .aria_label(name.clone())
                .when(is_selected, |this| this.bg(theme.list_active))
                .when(!is_selected, |this| {
                    this.hover(|this| this.bg(theme.list_hover))
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select(grantee.clone(), window, cx);
                }))
                .child(Icon::new(icon).small().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().child(name))
                .when(is_own, |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("you"),
                    )
                })
                .when(role.is_some_and(|role| role.superuser), |this| {
                    this.child(
                        Icon::new(IconName::Crown)
                            .xsmall()
                            .text_color(theme.warning),
                    )
                })
                .into_any_element(),
        )
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
            range.filter_map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
        });
        v_flex()
            .w(px(270.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .p_2()
                    .gap_1()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.search)
                                .small()
                                .cleanable(true)
                                .aria_label("Filter roles"),
                        ),
                    )
                    .child(
                        Button::new("new")
                            .icon(IconName::Plus)
                            .small()
                            .ghost()
                            .disabled(!self.roles.can_create)
                            .tooltip(match self.roles.can_create {
                                true => "New role…",
                                false => "You may not create roles",
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit(true, window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(uniform_list("roles", self.shown.len(), rows).size_full()),
            )
            .child(
                div().p_2().child(
                    ui::checkbox("system", "Roles of the server")
                        .checked(self.shows_system)
                        .on_click(cx.listener(|this, on: &bool, _, cx| {
                            this.shows_system = *on;
                            this.arrange(cx);
                        })),
                ),
            )
    }

    fn summary(&self, role: &RoleDetails, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let terms = self.server.read(cx).terms().roles;
        // Where users and roles are different things, one can be locked.
        let is_group = role.is_group || !role.can_login && !terms.only_members;
        let attributes = [
            (role.can_login, "may log in"),
            (is_group, "group, may not log in"),
            (!role.can_login && !is_group, "may not log in"),
            (role.superuser, "superuser"),
            (role.create_databases, "creates databases"),
            (role.create_roles, "creates roles"),
            (role.replication, "replication"),
            (role.bypasses_policies, "bypasses row security"),
            (!role.inherits, "doesn't inherit"),
        ];
        let attributes = attributes.into_iter().filter(|(has_it, _)| *has_it);
        let mut facts = Vec::new();
        if let Some(limit) = role.connection_limit {
            facts.push(format!("at most {limit} connections"));
        }
        if role.can_login {
            facts.extend(match role.password {
                PasswordState::None => Some(terms.no_password.to_owned()),
                PasswordState::Weak => Some(terms.weak_password.to_owned()),
                PasswordState::Unknown | PasswordState::Set => None,
            });
        }
        facts.extend(role.notes.iter().cloned());
        if let Some(until) = &role.valid_until {
            facts.push(format!("password works until {until}"));
        }
        let names = |names: Vec<String>| match names.is_empty() {
            true => "nobody".to_owned(),
            false => names.join(", "),
        };
        let groups = role.member_of.iter().map(|member| {
            let is_off = terms.membership_options.iter().any(|option| {
                option.is_only_for_logins && (option.field)(&mut member.clone()) == &Some(false)
            });
            match is_off && role.can_login {
                true => format!("{} (not active from login)", member.role),
                false => member.role.clone(),
            }
        });
        let is_member = |member: &Membership| member.role == role.name;
        let members = self.roles.roles.iter();
        let members = members.filter(|other| other.member_of.iter().any(is_member));
        let members = members.map(|member| member.name.clone());
        let line = |name: &'static str, value: String| {
            h_flex()
                .gap_2()
                .items_start()
                .text_sm()
                .child(
                    div()
                        .w(px(90.))
                        .flex_shrink_0()
                        .text_color(theme.muted_foreground)
                        .child(name),
                )
                .child(div().flex_1().min_w_0().child(value))
        };
        let can_edit = !role.is_system
            && (self.roles.is_superuser
                || self.roles.can_create
                || role.name == self.roles.current);
        let is_own = role.name == self.roles.current;
        v_flex()
            .flex_shrink_0()
            .p_3()
            .gap_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(role.name.clone()),
                    )
                    .children(attributes.map(|(_, name)| match name {
                        "superuser" | "bypasses row security" => {
                            Tag::warning().outline().small().child(name)
                        }
                        _ => Tag::secondary().small().child(name),
                    }))
                    .child(div().flex_1())
                    .child(
                        Button::new("edit")
                            .label("Edit…")
                            .small()
                            .outline()
                            .disabled(!can_edit)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("drop")
                            .label("Drop…")
                            .small()
                            .outline()
                            .danger()
                            .disabled(!self.roles.can_create || role.is_system || is_own)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.drop_role(window, cx);
                            })),
                    ),
            )
            .children(role.comment.clone().map(|comment| line("Comment", comment)))
            .child(line(
                "Member of",
                match role.member_of.is_empty() {
                    true => "no group".into(),
                    false => names(groups.collect()),
                },
            ))
            .child(line("Members", names(members.collect())))
            .when(!facts.is_empty(), |this| {
                this.child(line("Login", facts.join(", ")))
            })
            .when(role.superuser, |this| {
                this.child(line(
                    "Privileges",
                    "A superuser may do everything, whatever is granted below.".into(),
                ))
            })
    }
}

impl Render for RolesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let server = self.server.clone();
        self.poll.look(
            &server,
            None,
            |this: &mut Self| &mut this.poll,
            async |link| link.admin.roles(&link.session).await,
            Self::got,
            cx,
        );
        let summary = self.role().cloned();
        let summary = summary.map(|role| self.summary(&role, cx).into_any_element());
        let everyone = (self.selected == Some(Grantee::Everyone)).then(|| {
            v_flex()
                .flex_shrink_0()
                .p_3()
                .gap_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Everyone (public)"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("What every role may do, including those created later."),
                )
        });
        v_flex()
            .size_full()
            .children(
                self.poll
                    .error
                    .clone()
                    .map(|error| ui::banner(error, true, cx)),
            )
            .children(
                self.roles
                    .note
                    .clone()
                    .map(|note| ui::banner(note, false, cx)),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(self.list(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .children(summary)
                            .children(everyone)
                            .child(div().flex_1().min_h_0().child(self.privileges.clone())),
                    ),
            )
    }
}
