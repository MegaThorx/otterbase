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
use otterbase_core::admin::{Grant, GrantAction, GrantChange, GrantKind, GrantObject, Grantee};

use super::{
    super::{
        actions::{change, how_they_count},
        server::{Link, Server},
    },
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

    /// Whether it says something without any change.
    fn is_worth_it(&self) -> bool {
        !self.now.is_empty() || self.object.kind.is_whole()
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
    /// Privileges that only the server could list.
    offered: Vec<(GrantKind, Vec<String>)>,
    notes: Vec<String>,
    /// Also those on the whole server that the role doesn't have.
    shows_all: bool,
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
            offered: Vec::new(),
            notes: Vec::new(),
            shows_all: false,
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
            .retain(|line| line.is_worth_it() || line.is_changed());
        self.arrange(cx);
    }

    #[cfg(test)]
    pub fn grantee(&self) -> Option<&Grantee> {
        self.grantee.as_ref()
    }

    #[cfg(test)]
    pub fn has_read(&self) -> bool {
        self.reading.is_none()
    }

    #[cfg(test)]
    pub fn toggle_named(&mut self, object: &str, privilege: &str, cx: &mut Context<Self>) {
        let mut lines = self.lines.iter();
        let ix = lines.position(|line| line.object.title() == object);
        self.toggle(ix.unwrap(), privilege, false, cx);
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
                    Ok(grants) => {
                        this.lines = grants.grants.into_iter().map(Line::new).collect();
                        this.is_cut = grants.is_cut;
                        this.offered = grants.offered;
                        this.notes = grants.notes;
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
            // They have a place of their own.
            if line.object.kind.is_whole() {
                return false;
            }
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
        privilege: &str,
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

    /// Every privilege for an object, also those that only this server knows.
    fn privileges(&self, link: &Link, line: &Line) -> Vec<String> {
        let kind = line.object.kind;
        let known = link.admin.privileges(link.connection.server(), kind);
        let mut all: Vec<String> = known.iter().map(|name| (*name).to_owned()).collect();
        let offered = self.offered.iter().filter(|(other, _)| *other == kind);
        let offered = offered.flat_map(|(_, names)| names);
        for name in offered.chain(line.now.iter().map(|(name, _)| name)) {
            if !all.contains(name) {
                all.push(name.clone());
            }
        }
        all
    }

    fn chip(
        &self,
        ix: usize,
        line: &Line,
        privilege: String,
        has_options: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let has_options = has_options && self.grantee != Some(Grantee::Everyone);
        let now = Line::state(&line.now, &privilege);
        let wanted = Line::state(&line.wanted, &privilege);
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
        let hint = match (wanted, has_options) {
            (None, false) => "Click to grant",
            (None, true) => "Click to grant, right-click to let the role pass it on",
            (Some(true), false) => "May pass it on. Click to revoke",
            (Some(false), false) => "Click to revoke",
            (Some(true), true) => {
                "May pass it on. Click to revoke, right-click to only take that away"
            }
            (Some(false), true) => "Click to revoke, right-click to let the role pass it on",
        };
        let clicked = privilege.clone();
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
                this.toggle(ix, &clicked, false, cx);
            }))
            .when(has_options, |this| {
                this.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, _, cx| this.toggle(ix, &privilege, true, cx)),
                )
            })
            .tooltip(move |window, cx| {
                gpui_kit::component::tooltip::Tooltip::new(hint).build(window, cx)
            })
            .into_any_element()
    }

    /// What the role may do everywhere, which comes before everything else.
    fn whole(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let link = self.server.read(cx).link()?.clone();
        let terms = link.terms().roles;
        let mut blocks = Vec::new();
        let mut hidden = 0;
        for (ix, line) in self.lines.iter().enumerate() {
            if !line.object.kind.is_whole() {
                continue;
            }
            let all = self.privileges(&link, line);
            let count = all.len();
            let is_shown = |name: &String| {
                self.shows_all
                    || Line::state(&line.now, name).is_some()
                    || Line::state(&line.wanted, name).is_some()
            };
            let shown: Vec<_> = all.into_iter().filter(is_shown).collect();
            hidden += count - shown.len();
            let is_empty = shown.is_empty();
            let chips = shown
                .into_iter()
                .map(|name| self.chip(ix, line, name, terms.has_grant_options, cx));
            let chips: Vec<_> = chips.collect();
            let muted = cx.theme().muted_foreground;
            blocks.push(
                h_flex()
                    .gap_3()
                    .items_start()
                    .text_sm()
                    .child(
                        div()
                            .w(px(110.))
                            .flex_shrink_0()
                            .text_color(muted)
                            .child(line.object.kind.name()),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .flex_wrap()
                            .gap_1()
                            .children(chips)
                            .when(is_empty, |this| {
                                this.child(div().text_color(muted).child("nothing"))
                            }),
                    ),
            );
        }
        if blocks.is_empty() {
            return None;
        }
        let label = match (self.shows_all, hidden) {
            (true, _) => "Show less".to_owned(),
            (false, hidden) => format!("Show {} more", ui::grouped(hidden)),
        };
        Some(
            v_flex()
                .id("whole")
                .flex_shrink_0()
                .max_h(px(260.))
                .overflow_y_scroll()
                .px_3()
                .pt_2()
                .pb_1()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .children(blocks)
                .when(self.shows_all || hidden > 0, |this| {
                    this.child(
                        h_flex().pl(px(118.)).child(
                            Button::new("show-all")
                                .label(label)
                                .xsmall()
                                .ghost()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.shows_all = !this.shows_all;
                                    cx.notify();
                                })),
                        ),
                    )
                })
                .into_any_element(),
        )
    }

    fn row(&self, place: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ix = *self.shown.get(place)?;
        let line = self.lines.get(ix)?;
        let link = self.server.read(cx).link()?.clone();
        let terms = link.terms().roles;
        let all = self.privileges(&link, line);
        let has_all = all
            .iter()
            .all(|name| Line::state(&line.wanted, name).is_some());
        let chips = all
            .iter()
            .map(|name| self.chip(ix, line, name.clone(), terms.has_grant_options, cx));
        let chips: Vec<_> = chips.collect();
        // Where tables have more privileges than fit, these get all the room.
        let of_tables = link
            .admin
            .privileges(link.connection.server(), GrantKind::Table);
        let is_long = of_tables.len() > 8;
        let theme = cx.theme();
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
                        .child(terms.name_of(line.object.kind)),
                )
                .child(
                    h_flex()
                        .map(|this| match is_long {
                            true => this.w(px(250.)).flex_shrink_0(),
                            false => this.flex_1().min_w(px(90.)),
                        })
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
                        .map(|this| match is_long {
                            true => this.flex_1(),
                            false => this.w(px(500.)),
                        })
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
                                    for name in &all {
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
        let kinds = self.server.read(cx).terms().roles.kinds;
        let named = move |kind: Option<GrantKind>| {
            let known = kinds.iter().find(|(other, _)| Some(*other) == kind);
            known.map_or("All kinds", |(_, name)| name)
        };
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
                    .label(named(kind))
                    .small()
                    .ghost()
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        let kinds = kinds.iter().map(|(kind, _)| Some(*kind));
                        for other in std::iter::once(None).chain(kinds) {
                            let this = this.clone();
                            menu = menu.item(
                                PopupMenuItem::new(named(other))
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
        let mut count = ui::count(statements.len(), "statement", "statements");
        if let (Some(link), 2..) = (self.server.read(cx).link(), statements.len()) {
            count = format!("{count}, {}", how_they_count(&link.connection));
        }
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
                            .child(count),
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
                                this.lines.retain(Line::is_worth_it);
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
        let mut lines = self.lines.iter();
        let has_whole = self.lines.iter().any(|line| line.object.kind.is_whole());
        let has_none = !lines.any(|line| !line.object.kind.is_whole());
        let message = match (has_none, self.reading.is_some()) {
            (_, true) => "",
            (true, _) if has_whole => "Nothing is granted on single databases or anything in them.",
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
            .children(
                self.notes
                    .iter()
                    .map(|note| ui::banner(note.clone(), false, cx)),
            )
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
            .children(self.whole(cx))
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
