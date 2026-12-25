//! Who may log in, and who may do what.

mod add;
mod form;
mod privileges;

use std::rc::Rc;

use gpui_kit::{
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        Icon, h_flex,
        input::{InputEvent, InputState},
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
use crate::{
    state::notices,
    ui::{self, ActiveLook as _, Letters as _, size},
};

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
    /// A new role was asked for before it was known who may make one.
    wants_new: bool,
}

impl RolesView {
    pub fn new(server: Entity<Server>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter roles"));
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
            wants_new: false,
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.poll.restart();
        self.privileges.update(cx, Privileges::refresh);
        cx.notify();
    }

    /// Asks for a new role as soon as the roles have been read.
    pub fn ask_for_new(&mut self, cx: &mut Context<Self>) {
        self.wants_new = true;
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
        let look = *cx.look();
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
        let color = match role {
            Some(role) if role.superuser => look.danger,
            Some(role) if role.can_login => look.accent,
            _ => look.quiet,
        };
        let about = match role {
            None => "Every role".to_owned(),
            Some(role) if role.superuser => "Superuser".into(),
            Some(role) if role.can_login => "Can log in".into(),
            Some(role) => match self.members(&role.name).count() {
                0 => "Can't log in".into(),
                members => format!("Group of {}", ui::grouped(members)),
            },
        };
        let about = if is_own {
            format!("{about}, this is you")
        } else {
            about
        };
        Some(
            div()
                .w_full()
                .h(size(48.))
                .px(size(8.))
                .py(size(2.))
                .child(
                    h_flex()
                        .id(ix)
                        .test_support()
                        .size_full()
                        .px(size(12.))
                        .gap(size(10.))
                        .rounded(size(12.))
                        .body()
                        .role(Role::ListItem)
                        .aria_label(name.clone())
                        .when(is_selected, |this| this.bg(look.chosen))
                        .when(!is_selected, |this| {
                            this.hover(|this| this.bg(look.chosen.opacity(0.35)))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select(grantee.clone(), window, cx);
                        }))
                        .child(Icon::new(icon).size(size(16.)).text_color(color))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .title_font()
                                        .font_weight(FontWeight::BOLD)
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .small_text()
                                        .text_color(match is_selected {
                                            true => look.text,
                                            false => look.quiet,
                                        })
                                        .child(about),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Who is directly in this group.
    fn members(&self, group: &str) -> impl Iterator<Item = &RoleDetails> {
        let is_in = move |member: &Membership| member.role == group;
        let roles = self.roles.roles.iter();
        roles.filter(move |role| role.member_of.iter().any(is_in))
    }

    fn list(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = cx.processor(|this: &mut Self, range: std::ops::Range<usize>, _, cx| {
            range.filter_map(|ix| this.row(ix, cx)).collect::<Vec<_>>()
        });
        v_flex()
            .w(size(280.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(cx.look().line)
            .child(
                h_flex()
                    .px(size(12.))
                    .py(size(8.))
                    .gap(size(4.))
                    .child(
                        div()
                            .flex_1()
                            .child(ui::search_field(&self.search, cx).aria_label("Filter roles")),
                    )
                    .when(self.roles.can_create, |this| {
                        this.child(
                            ui::icon_button("new", IconName::Plus, "New role…", cx).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.edit(true, window, cx);
                                }),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(uniform_list("roles", self.shown.len(), rows).size_full()),
            )
            .child(
                div().px(size(16.)).py(size(12.)).child(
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
        let look = *cx.look();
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
        let members = self.members(&role.name).map(|member| member.name.clone());
        let line = |name: &'static str, value: String| {
            h_flex()
                .gap(size(8.))
                .items_start()
                .body()
                .child(
                    div()
                        .w(size(90.))
                        .flex_shrink_0()
                        .text_color(look.quiet)
                        .child(name),
                )
                .child(div().flex_1().min_w_0().child(value))
        };
        let can_edit = !role.is_system
            && (self.roles.is_superuser
                || self.roles.can_create
                || role.name == self.roles.current);
        let is_own = role.name == self.roles.current;
        let can_drop = self.roles.can_create && !role.is_system && !is_own;
        v_flex()
            .flex_shrink_0()
            .px(size(20.))
            .pt(size(8.))
            .pb(size(12.))
            .gap(size(6.))
            .child(
                h_flex()
                    .gap(size(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .page_title()
                            .truncate()
                            .child(role.name.clone()),
                    )
                    .when(can_edit, |this| {
                        this.child(ui::plain_button("edit", "Edit…").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.edit(false, window, cx);
                            },
                        )))
                    })
                    .when(can_drop, |this| {
                        this.child(
                            ui::ghost_button("drop", "Drop…")
                                .icon(IconName::Trash)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.drop_role(window, cx);
                                })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(size(6.))
                    .children(attributes.map(|(_, name)| {
                        let tone = match name {
                            "superuser" | "bypasses row security" => ui::Tone::Warning,
                            _ => ui::Tone::Plain,
                        };
                        ui::tag(name, tone, cx).flex_shrink_0()
                    })),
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.wants_new && !self.roles.roles.is_empty() {
            self.wants_new = false;
            if self.roles.can_create {
                cx.defer_in(window, |this, window, cx| this.edit(true, window, cx));
            }
        }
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
                .px(size(20.))
                .pt(size(8.))
                .pb(size(12.))
                .gap(size(4.))
                .child(div().page_title().child("Everyone (public)"))
                .child(
                    div()
                        .body()
                        .text_color(cx.look().quiet)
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
