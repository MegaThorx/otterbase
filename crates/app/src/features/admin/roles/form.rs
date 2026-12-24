//! Creating, changing, and dropping a role.

use std::rc::Rc;

use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Password,
    admin::{Membership, PasswordChange, PasswordState, RoleDetails, Roles, Tie},
    dialect::redact,
};

use super::super::{
    actions::run,
    server::{Link, Server},
};
use crate::ui;

struct RoleForm {
    link: Link,
    roles: Rc<Roles>,
    before: Option<RoleDetails>,
    after: RoleDetails,
    name: Entity<InputState>,
    password: Entity<InputState>,
    repeated: Entity<InputState>,
    limit: Entity<InputState>,
    until: Entity<InputState>,
    comment: Entity<InputState>,
    removes_password: bool,
    /// Hashed once, and not for every letter: that is slow on purpose, and
    /// the text of the statements would change each time.
    statements: Vec<String>,
    problem: Option<SharedString>,
}

pub fn open(
    server: &Entity<Server>,
    roles: Rc<Roles>,
    role: Option<RoleDetails>,
    done: impl Fn(String, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(link) = server.read(cx).link().cloned() else {
        return;
    };
    let title: SharedString = match &role {
        Some(role) => format!("Edit {}", role.name).into(),
        None => "New role".into(),
    };
    let ok = if role.is_some() { "Save" } else { "Create" };
    let form = cx.new(|cx| RoleForm::new(link, roles, role, window, cx));
    let name = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog, window, _| {
        let (saved, done) = (form.clone(), done.clone());
        dialog
            .title(title.clone())
            .w(px(680.))
            .child(
                div()
                    .id("role-form")
                    .max_h((window.viewport_size().height * 0.7).min(px(720.)))
                    .overflow_y_scroll()
                    .child(form.clone()),
            )
            .footer(ui::dialog_footer(ok))
            .on_ok(move |_, _, cx| saved.update(cx, |form, cx| form.save(done.clone(), cx)))
    });
    name.update(cx, |input, cx| input.focus(window, cx));
    ui::hold_focus(window, cx);
}

impl RoleForm {
    fn new(
        link: Link,
        roles: Rc<Roles>,
        before: Option<RoleDetails>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let after = before.clone().unwrap_or_default();
        let terms = link.terms().roles;
        let mut input = |text: String, placeholder: &'static str, is_secret: bool| {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(is_secret)
                    .default_value(text)
            });
            cx.subscribe(&input, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.changed(cx);
                }
            })
            .detach();
            input
        };
        let kept = match after.password {
            PasswordState::None => "no password",
            _ if before.is_some() => "unchanged",
            _ => "no password",
        };
        let limit = after.connection_limit.map(|limit| limit.to_string());
        let mut this = Self {
            name: input(after.name.clone(), terms.name_hint, false),
            password: input(String::new(), kept, true),
            repeated: input(String::new(), "", true),
            limit: input(limit.unwrap_or_default(), "no limit", false),
            until: input(
                after.valid_until.clone().unwrap_or_default(),
                "forever, or 2030-12-31 23:59",
                false,
            ),
            comment: input(after.comment.clone().unwrap_or_default(), "", false),
            link,
            roles,
            before,
            after,
            removes_password: false,
            statements: Vec::new(),
            problem: None,
        };
        this.changed(cx);
        this
    }

    /// Reads the fields again and writes the statements for them. Those have a
    /// stand-in for the password.
    fn changed(&mut self, cx: &mut Context<Self>) {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let some = |text: String| (!text.is_empty()).then_some(text);
        self.after.name = text(&self.name);
        self.after.valid_until = some(text(&self.until));
        self.after.comment = some(text(&self.comment));
        let limit = text(&self.limit);
        let password = self.password.read(cx).value();
        self.problem = None;
        self.after.connection_limit = match limit.as_str() {
            "" => None,
            limit => {
                let limit = limit
                    .parse::<u32>()
                    .ok()
                    .filter(|limit| *limit <= i32::MAX as u32);
                if limit.is_none() {
                    self.problem = Some("The number of connections isn't a number.".into());
                }
                limit
            }
        };
        if self.after.name.is_empty() {
            self.problem = Some("The role needs a name.".into());
        } else if password != self.repeated.read(cx).value() {
            self.problem = Some("The two passwords are different.".into());
        }
        let has_password = !password.is_empty();
        let change = match (has_password, self.removes_password) {
            (true, _) => PasswordChange::Set(Password::new("***")),
            (false, true) => PasswordChange::Remove,
            (false, false) => PasswordChange::Keep,
        };
        self.statements = self.write(&change);
        cx.notify();
    }

    fn write(&self, password: &PasswordChange) -> Vec<String> {
        let server = self.link.connection.server();
        let before = self.before.as_ref();
        self.link
            .admin
            .change_role(server, before, &self.after, password)
    }

    /// Whether the dialog may close.
    fn save(&mut self, done: impl Fn(String, &mut App) + 'static, cx: &mut Context<Self>) -> bool {
        self.changed(cx);
        if self.problem.is_some() {
            return false;
        }
        let password = self.password.read(cx).value();
        let password = match (password.is_empty(), self.removes_password) {
            (false, _) => PasswordChange::Set(Password::new(password.to_string())),
            (true, true) => PasswordChange::Remove,
            (true, false) => PasswordChange::Keep,
        };
        let connection = self.link.connection.clone();
        let admin = self.link.admin;
        let (before, after) = (self.before.clone(), self.after.clone());
        let server = connection.server().clone();
        let name = admin.role_name(&server, before.as_ref(), &after);
        // Hashing takes some milliseconds.
        let write = cx.background_spawn(async move {
            admin.change_role(&server, before.as_ref(), &after, &password)
        });
        cx.spawn(async move |_, cx| {
            let statements = write.await;
            if statements.is_empty() {
                return;
            }
            cx.update(|cx| {
                run(
                    "The role wasn't saved",
                    connection,
                    statements,
                    cx,
                    move |_, cx| {
                        done(name, cx);
                    },
                );
            });
        })
        .detach();
        true
    }

    fn join(&mut self, role: String, cx: &mut Context<Self>) {
        let mut new = Membership {
            role,
            ..Membership::default()
        };
        for option in self.link.terms().roles.membership_options {
            let is_on = |member: &Membership| *(option.field)(&mut member.clone()) != Some(false);
            if option.is_exclusive && self.after.member_of.iter().any(is_on) {
                *(option.field)(&mut new) = Some(false);
            }
        }
        self.after.member_of.push(new);
        self.changed(cx);
    }

    /// Whether it is nothing but a name that others can be members of.
    fn is_bare(&self) -> bool {
        let is_group = self.before.as_ref().map(|role| role.is_group);
        self.link.terms().roles.only_members && is_group.unwrap_or(!self.after.can_login)
    }

    fn groups(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let options = self.link.terms().roles.membership_options;
        let rows = self.after.member_of.iter().enumerate().map(|(ix, member)| {
            // Roles that nobody logs in with have those of others anyway.
            let of_login = options
                .iter()
                .filter(|it| self.after.can_login || !it.is_only_for_logins);
            let options = of_login.map(|option| {
                let is_on = (option.field)(&mut member.clone()).unwrap_or(true);
                let id = SharedString::from(format!("{}-{ix}", option.label));
                gpui_kit::component::checkbox::Checkbox::new(id)
                    .label(option.label)
                    .checked(is_on)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        let all = this.after.member_of.iter_mut().enumerate();
                        for (other, member) in all {
                            if other == ix {
                                *(option.field)(member) = Some(*on);
                            } else if *on && option.is_exclusive {
                                *(option.field)(member) = Some(false);
                            }
                        }
                        this.changed(cx);
                    }))
            });
            let options: Vec<_> = options.collect();
            h_flex()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(member.role.clone()),
                )
                .children(options)
                .child(
                    gpui_kit::component::checkbox::Checkbox::new(("may-add", ix))
                        .label("may add others")
                        .checked(member.admin)
                        .on_click(cx.listener(move |this, on: &bool, _, cx| {
                            this.after.member_of[ix].admin = *on;
                            this.changed(cx);
                        })),
                )
                .child(
                    Button::new(("leave", ix))
                        .icon(gpui_kit::assets::IconName::X)
                        .xsmall()
                        .ghost()
                        .tooltip("Leave this group")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.after.member_of.remove(ix);
                            this.changed(cx);
                        })),
                )
        });
        let rows: Vec<_> = rows.collect();
        let is_free = |role: &&RoleDetails| {
            let own = self.before.as_ref().map(|role| &role.name);
            Some(&role.name) != own
                && !self
                    .after
                    .member_of
                    .iter()
                    .any(|member| member.role == role.name)
        };
        let others = self.roles.roles.iter().filter(is_free);
        let others: Vec<String> = others.map(|role| role.name.clone()).collect();
        let this = cx.weak_entity();
        v_flex()
            .gap_1p5()
            .when(rows.is_empty(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("In no group."),
                )
            })
            .children(rows)
            .child(
                h_flex().child(
                    Button::new("join")
                        .label("Add to group")
                        .small()
                        .outline()
                        .dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            for name in others.clone() {
                                let this = this.clone();
                                menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                                    move |_, _, cx| {
                                        let role = name.clone();
                                        let _ = this.update(cx, |this, cx| this.join(role, cx));
                                    },
                                ));
                            }
                            menu.scrollable(true)
                        }),
                ),
            )
    }
}

impl Render for RoleForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let terms = self.link.terms().roles;
        let is_bare = self.is_bare();
        let is_group = self.before.as_ref().is_some_and(|role| role.is_group);
        let is_limited = self.before.as_ref().is_some_and(|role| role.is_limited);
        let is_superuser = self.roles.is_superuser;
        let mut role = self.after.clone();
        let boxes = terms.attributes.iter().map(|attribute| {
            let field = attribute.field;
            div().w(relative(0.5)).child(
                ui::checkbox(attribute.id, attribute.label)
                    .checked(*field(&mut role))
                    .disabled(is_group || attribute.is_special && !is_superuser)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        *field(&mut this.after) = *on;
                        this.changed(cx);
                    })),
            )
        });
        let boxes: Vec<_> = boxes.collect();
        let groups = self.groups(cx).into_any_element();
        let theme = cx.theme();
        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .gap_3()
                .child(div().w(px(160.)).flex_shrink_0().text_sm().child(label))
                .child(div().flex_1().child(Input::new(input).aria_label(label)))
        };
        let heading = |text: &'static str| {
            div()
                .pt_1()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        };
        let several = (self.statements.len() > 1
            && !self.link.connection.capabilities().transactional_ddl)
            .then_some("Each statement takes effect at once. If one fails, those before it stay.");
        let rules = self.link.connection.dialect().lex_rules();
        let sql = redact(&self.statements.join(";\n"), rules).into_owned();
        let had_password = self
            .before
            .as_ref()
            .is_some_and(|role| role.password != PasswordState::None);
        v_flex()
            .gap_2()
            .pr_2()
            .child(match is_group || is_limited {
                // The server can't rename those, or not for this user.
                true => h_flex()
                    .gap_3()
                    .text_sm()
                    .child(div().w(px(160.)).flex_shrink_0().child("Name"))
                    .child(self.after.name.clone()),
                false => field("Name", &self.name),
            })
            .when(!is_bare, |this| {
                this.child(field("Password", &self.password))
                    .child(field("Repeat password", &self.repeated))
            })
            .when(had_password && !is_bare, |this| {
                this.child(
                    h_flex().pl(px(172.)).child(
                        ui::checkbox("no-password", terms.remove_password)
                            .checked(self.removes_password)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.removes_password = *on;
                                this.changed(cx);
                            })),
                    ),
                )
            })
            .when(terms.has_expiry && !is_limited, |this| {
                this.child(field("Password works until", &self.until))
            })
            .when(!is_bare && !is_limited, |this| {
                this.child(field("Most connections", &self.limit))
            })
            .when(terms.has_comment && !is_limited, |this| {
                this.child(field("Comment", &self.comment))
            })
            .when(!is_limited, |this| {
                this.child(heading("Attributes"))
                    .child(h_flex().flex_wrap().gap_y_1p5().children(boxes))
                    .child(heading("Groups"))
                    .child(groups)
            })
            .when(is_limited, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("You may only change your own password."),
                )
            })
            .children(
                self.problem
                    .clone()
                    .map(|problem| div().text_sm().text_color(theme.danger).child(problem)),
            )
            .child(heading("What will run"))
            .child(match sql.is_empty() {
                true => div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Nothing has changed.")
                    .into_any_element(),
                false => ui::code_block((sql + ";").into(), cx).into_any_element(),
            })
            .children(several.map(|text| {
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text)
            }))
    }
}

/// Asks who gets what a role owns, and drops it.
struct DropForm {
    link: Link,
    roles: Rc<Roles>,
    name: String,
    ties: Vec<Tie>,
    heir: Option<String>,
}

pub fn confirm_drop(
    server: &Entity<Server>,
    roles: Rc<Roles>,
    name: String,
    ties: Vec<Tie>,
    done: impl Fn(&mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(link) = server.read(cx).link().cloned() else {
        return;
    };
    let title = SharedString::from(format!("Drop {name}?"));
    let has_here = ties.iter().any(|tie| tie.is_here || tie.database.is_none());
    let form = cx.new(|_| DropForm {
        link,
        heir: has_here.then(|| roles.current.clone()),
        roles,
        name,
        ties,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let (dropped, done) = (form.clone(), done.clone());
        dialog
            .title(title.clone())
            .w(px(560.))
            .child(form.clone())
            .footer(ui::dialog_footer("Drop role"))
            .on_ok(move |_, _, cx| {
                let form = dropped.read(cx);
                let (connection, statements) = (form.link.connection.clone(), form.statements());
                let done = done.clone();
                run(
                    "The role wasn't dropped",
                    connection,
                    statements,
                    cx,
                    move |_, cx| done(cx),
                );
                true
            })
    });
    ui::hold_focus(window, cx);
}

impl DropForm {
    fn statements(&self) -> Vec<String> {
        self.link.admin.drop_role(&self.name, self.heir.as_deref())
    }
}

impl Render for DropForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let terms = self.link.terms().roles;
        let ties = self.ties.iter().map(|tie| {
            if !terms.has_owners {
                let place = tie.database.as_deref().unwrap_or_default();
                return format!(
                    "In {place}: {}",
                    ui::count(tie.owns as usize, "object", "objects")
                );
            }
            let place = match &tie.database {
                Some(name) => format!("In {name}"),
                None => "On the server, such as databases".into(),
            };
            format!(
                "{place}: owns {}, has privileges on {}",
                ui::count(tie.owns as usize, "object", "objects"),
                ui::grouped(tie.granted as usize)
            )
        });
        let ties: Vec<_> = ties.collect();
        let elsewhere = self
            .ties
            .iter()
            .filter(|tie| !tie.is_here && tie.database.is_some());
        let elsewhere: Vec<_> = elsewhere.filter_map(|tie| tie.database.clone()).collect();
        let heir = self.heir.clone();
        let label = match &heir {
            Some(heir) => format!("Give it to {heir}, and take the privileges away"),
            None => "Leave it, which only works if there is nothing".into(),
        };
        let others = self.roles.roles.iter();
        let others = others.filter(|role| role.name != self.name && !role.is_system);
        let others: Vec<String> = others.map(|role| role.name.clone()).collect();
        let this = cx.weak_entity();
        v_flex()
            .gap_3()
            .text_sm()
            .map(|this| match (ties.is_empty(), terms.has_owners) {
                (true, true) => this.child("This role owns nothing and has no privileges."),
                (true, false) => {
                    this.child("No view, routine, trigger, or event runs with its rights.")
                }
                (false, true) => this.children(ties),
                (false, false) => this
                    .child(
                        "Views, routines, triggers, or events run with its rights. They stay, \
                         but they fail once it is gone, and some servers refuse to drop it.",
                    )
                    .children(ties),
            })
            .when(!self.ties.is_empty() && terms.has_owners, |parent| {
                parent.child(
                    Button::new("heir")
                        .label(label)
                        .outline()
                        .small()
                        .dropdown_caret(true)
                        .dropdown_menu(move |mut menu, _, _| {
                            let none = std::iter::once(None);
                            for other in none.chain(others.iter().cloned().map(Some)) {
                                let this = this.clone();
                                let label = other.clone().unwrap_or_else(|| "Leave it".into());
                                menu = menu.item(
                                    PopupMenuItem::new(label).checked(other == heir).on_click(
                                        move |_, _, cx| {
                                            let heir = other.clone();
                                            let _ = this.update(cx, |this, cx| {
                                                this.heir = heir;
                                                cx.notify();
                                            });
                                        },
                                    ),
                                );
                            }
                            menu.scrollable(true)
                        }),
                )
            })
            .when(!elsewhere.is_empty(), |this| {
                this.child(div().text_color(theme.warning).child(format!(
                    "It also has something in {}. That has to be given away while connected \
                     there, or the server refuses to drop the role.",
                    elsewhere.join(", ")
                )))
            })
            .child(ui::code_block(
                (self.statements().join(";\n") + ";").into(),
                cx,
            ))
    }
}
