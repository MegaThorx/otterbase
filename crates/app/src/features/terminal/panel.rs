//! The panel with all terminals.

use std::collections::HashMap;

use gpui_kit::{
    assets::IconName,
    base::dock::DockPlacement,
    component::{
        Disableable as _, Icon, Sizable as _, h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{Environment, client::ClientError};
use uuid::Uuid;

use super::{
    active, client, programs,
    session::{Session, Start, State as Run},
    view::TerminalView,
};
use crate::{
    registry::{RunCommand, Tool},
    state::State,
    ui::{self, ActiveLook as _, Letters as _, Scene, size},
};

pub struct Terminals {
    open: Vec<Terminal>,
    shown: usize,
    focus: FocusHandle,
}

struct Terminal {
    id: usize,
    view: Entity<TerminalView>,
    /// `None` for a shell.
    connection: Option<Uuid>,
    title: SharedString,
    environment: Environment,
    is_read_only: bool,
    /// How to get the program, if that is what is missing.
    install: Entity<Option<String>>,
    _changes: Subscription,
}

impl Terminals {
    /// The command that shows this panel.
    pub const COMMAND: &'static str = Self::ID;

    pub fn shown(&self) -> Option<Entity<TerminalView>> {
        self.open.get(self.shown).map(|open| open.view.clone())
    }

    pub fn open(&mut self, connection: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = self.start(connection, window, cx);
        self.open.push(terminal);
        self.show(self.open.len() - 1, window, cx);
    }

    fn start(
        &self,
        connection: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Terminal {
        let install = cx.new(|_| None);
        let connections = State::global(cx).connections.clone();
        let profile = connection.and_then(|id| connections.read(cx).profile(id).cloned());
        // One that is open may be from before a change of its settings. If
        // either says so, the program gets a read-only session.
        let opened = connection.and_then(|id| connections.read(cx).connection(id));
        let opened = opened.map(|open| open.profile().params.read_only);
        let is_read_only = opened.unwrap_or_default()
            || profile
                .as_ref()
                .is_some_and(|profile| profile.params.read_only);
        let session = match connection {
            Some(id) => {
                let opened = connections.update(cx, |connections, cx| connections.open(id, cx));
                let (folder, install) = (programs(id, cx), install.clone());
                let app = cx.to_async();
                let start = async move {
                    let connection = match opened.recv().await {
                        Ok(Ok(connection)) => connection,
                        Ok(Err(error)) => return Err(error.message.into()),
                        Err(_) => return Err("The connection was closed.".into()),
                    };
                    let client = connection
                        .client(folder, is_read_only)
                        .ok_or("This database has no command line program.")?;
                    let client = match client.recv().await {
                        Ok(Ok(client)) => client,
                        Ok(Err(error)) => {
                            if let ClientError::Missing { install: how, .. } = &error {
                                let how = how.clone().unwrap_or_default();
                                app.update(|cx| install.write(cx, Some(how)));
                            }
                            return Err(error.to_string().into());
                        }
                        Err(_) => return Err("The connection was closed.".into()),
                    };
                    let not_text = "The path of a private file isn't readable text.";
                    let mut environment = test_environment();
                    for (name, value) in client.environment {
                        environment.insert(name, value.into_string().map_err(|_| not_text)?);
                    }
                    let arguments = client.arguments.into_iter();
                    let arguments: Result<_, _> = arguments.map(|a| a.into_string()).collect();
                    Ok(Start {
                        program: Some((client.program, arguments.map_err(|_| not_text)?)),
                        environment,
                        without: client.without,
                        keep: Some(client.keep),
                    })
                };
                cx.new(|cx| Session::new(start, cx))
            }
            None => {
                let start = async {
                    Ok(Start {
                        // Tests must not depend on the user's shell, nor write
                        // into its history.
                        program: cfg!(test).then(|| ("/bin/sh".into(), Vec::new())),
                        environment: test_environment(),
                        without: Vec::new(),
                        keep: None,
                    })
                };
                cx.new(|cx| Session::new(start, cx))
            }
        };
        let changes = cx.observe_in(&session, window, |this, session, window, cx| {
            // As everywhere, leaving a program closes its terminal. Only one
            // that failed stays, so that the reason can be read.
            if session.read(cx).state == Run::Ended(Some(0)) {
                let ended = this
                    .open
                    .iter()
                    .position(|open| open.view.read(cx).session == session);
                if let Some(ix) = ended {
                    this.close(ix, window, cx);
                }
            }
            cx.notify();
        });
        let next = self.open.iter().map(|open| open.id + 1).max();
        Terminal {
            id: next.unwrap_or_default(),
            view: cx.new(|cx| TerminalView::new(session, window, cx)),
            title: match (&profile, connection.and_then(|id| client(id, cx))) {
                (Some(profile), Some((_, name))) if !profile.name.is_empty() => {
                    format!("{name}: {}", profile.name).into()
                }
                (Some(profile), Some((_, name))) => {
                    format!("{name}: {}", profile.params.label()).into()
                }
                _ => "Shell".into(),
            },
            environment: profile.as_ref().map(|p| p.environment).unwrap_or_default(),
            is_read_only,
            connection,
            install,
            _changes: changes,
        }
    }

    /// Starts the same again, in the same place.
    fn restart(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.open.get(ix) {
            let new = self.start(open.connection, window, cx);
            self.open[ix] = new;
            self.show(ix, window, cx);
        }
    }

    fn show(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = ix;
        match self.open.get(ix) {
            Some(open) => open.view.focus_handle(cx).focus(window, cx),
            None => self.focus.focus(window, cx),
        }
        cx.notify();
    }

    fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.open[ix].view.focus_handle(cx).is_focused(window);
        self.open.remove(ix);
        if self.shown > ix || self.shown == self.open.len() {
            self.shown = self.shown.saturating_sub(1);
        }
        if had_focus {
            self.show(self.shown, window, cx);
        }
        cx.notify();
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |ix: usize, open: &Terminal, cx: &mut Context<Self>| {
            let look = *cx.look();
            let is_shown = ix == self.shown;
            let title = open.view.read(cx).session.read(cx).title.clone();
            // A shell says where it is. What a program is on is known better.
            let title = title.filter(|_| open.connection.is_none());
            h_flex()
                .id(("terminal", open.id))
                .flex_shrink_0()
                .max_w(size(260.))
                .h(size(26.))
                .px(size(12.))
                .gap(size(6.))
                .rounded(size(10.))
                .title_font()
                .body()
                .map(|this| match is_shown {
                    true => this.bg(look.raised).font_weight(FontWeight::BOLD),
                    false => this
                        .text_color(look.quiet)
                        .hover(|this| this.bg(look.raised.opacity(0.5))),
                })
                .children(
                    ui::environment_tint(open.environment, cx)
                        .map(|tint| div().flex_shrink_0().size(size(8.)).rounded_full().bg(tint)),
                )
                .child(div().truncate().child(title.unwrap_or(open.title.clone())))
                .on_click(cx.listener(move |this, _, window, cx| this.show(ix, window, cx)))
        };
        let tabs: Vec<_> = self
            .open
            .iter()
            .enumerate()
            .map(|(ix, open)| tab(ix, open, cx))
            .collect();
        let shown = self.open.get(self.shown);
        let selected = shown.and_then(|open| open.view.read(cx).session.read(cx).selected_text());
        h_flex()
            .flex_shrink_0()
            .px(size(12.))
            .py(size(8.))
            .gap(size(8.))
            .child(
                h_flex()
                    .id("terminals")
                    .min_w_0()
                    .h(size(32.))
                    .p(size(3.))
                    .rounded(size(12.))
                    .bg(cx.look().field)
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(
                ui::icon_button("new", IconName::Plus, "New terminal", cx)
                    .dropdown_menu(|menu, _, cx| choices(menu, cx)),
            )
            .child(ui::gap())
            .child(
                ui::icon_button("copy-selected", IconName::Copy, "Copy what is selected", cx)
                    .disabled(selected.is_none())
                    .on_click(move |_, _, cx| {
                        if let Some(text) = selected.clone() {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    }),
            )
            .child(
                ui::icon_button("close", IconName::X, "Close this terminal", cx).on_click(
                    cx.listener(|this, _, window, cx| this.close(this.shown, window, cx)),
                ),
            )
    }

    /// What the user should know about what is typed here.
    fn note(open: &Terminal, cx: &App) -> Option<AnyElement> {
        open.connection?;
        let look = *cx.look();
        let color = ui::environment_tint(open.environment, cx);
        let text = match open.is_read_only {
            true => {
                "Statements typed here run without a warning. The session starts read-only, but \
                 can be told otherwise."
            }
            false if open.environment == Environment::Production => {
                "Statements typed here run without a warning, even on production."
            }
            false => "Statements typed here run without a warning.",
        };
        let line = h_flex()
            .flex_shrink_0()
            .mx(size(12.))
            .mb(size(8.))
            .px(size(12.))
            .py(size(6.))
            .gap(size(8.))
            .rounded(size(12.))
            .bg(look.field)
            .small_text()
            .text_color(look.quiet)
            .when_some(color, |this, color| {
                this.bg(color.opacity(0.12)).text_color(look.text)
            })
            .child(Icon::new(IconName::TriangleAlert).xsmall())
            .child(div().flex_1().min_w_0().child(text))
            .children(ui::environment_tag(open.environment, cx));
        Some(line.into_any_element())
    }

    /// Why nothing runs, and what can be done about it.
    fn ending(&self, open: &Terminal, cx: &mut Context<Self>) -> Option<AnyElement> {
        let ix = self.shown;
        let text: SharedString = match &open.view.read(cx).session.read(cx).state {
            Run::Starting | Run::Running => return None,
            Run::Ended(Some(code)) => format!("The program ended with code {code}.").into(),
            Run::Ended(None) => "The program was stopped.".into(),
            Run::Failed(error) => error.clone(),
        };
        let install = open.install.read(cx).clone();
        let origin = open.connection.and_then(|id| client(id, cx));
        let origin = origin.map_or("the database", |(client, _)| client.comes_with());
        let look = *cx.look();
        let again = ui::plain_button("again", "Start again")
            .on_click(cx.listener(move |this, _, window, cx| this.restart(ix, window, cx)));
        let line = v_flex()
            .flex_shrink_0()
            .px(size(16.))
            .pb(size(12.))
            .gap(size(8.))
            .body()
            .child(
                h_flex()
                    .gap(size(8.))
                    .child(div().flex_1().min_w_0().child(text))
                    .child(again),
            )
            .children(install.map(|install| match install.is_empty() {
                true => div()
                    .child(format!(
                        "It comes with {origin}. If you have it already, choose its folder in the \
                         settings.",
                    ))
                    .into_any_element(),
                false => v_flex()
                    .gap(size(4.))
                    .child("This installs it. If you have it already, choose its folder in the settings.")
                    .child(
                        h_flex()
                            .gap(size(4.))
                            .child(
                                div()
                                    .px(size(8.))
                                    .py(size(4.))
                                    .rounded(size(8.))
                                    .bg(look.raised)
                                    .font_family(ui::CODE_FONT)
                                    .child(install.clone()),
                            )
                            .child(ui::copy_button("copy", install)),
                    )
                    .into_any_element(),
            }));
        Some(line.into_any_element())
    }

    fn empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let connection = active(cx).and_then(|id| Some((id, client(id, cx)?.1)));
        let start =
            |id: &'static str, label: SharedString, of: Option<Uuid>, cx: &mut Context<Self>| {
                ui::plain_button(id, label)
                    .on_click(cx.listener(move |this, _, window, cx| this.open(of, window, cx)))
            };
        let client = connection.map(|(id, name)| {
            let connections = State::global(cx).connections.read(cx);
            let profile = connections.profile(id);
            let on = profile.map(|profile| match profile.name.is_empty() {
                true => profile.params.label(),
                false => profile.name.clone(),
            });
            let label = format!("{name} on {}", on.unwrap_or_default());
            start("client", label.into(), Some(id), cx)
        });
        ui::empty(Scene::Float, "No terminal is open", "")
            .children(client)
            .child(start("shell", "Shell".into(), None, cx))
            .into_any_element()
    }
}

fn test_environment() -> HashMap<String, String> {
    let variables: &[_] = match cfg!(test) {
        true => &[
            ("HISTFILE", "/dev/null"),
            ("PSQL_HISTORY", "/dev/null"),
            ("PSQLRC", "/dev/null"),
            ("MYSQL_HISTFILE", "/dev/null"),
            ("MARIADB_HISTFILE", "/dev/null"),
            // Nothing of the user's is read from there.
            ("HOME", "/nowhere"),
            ("ENV", "/dev/null"),
            ("PS1", "$ "),
        ],
        false => &[],
    };
    let variables = variables.iter();
    variables
        .map(|(name, value)| ((*name).into(), (*value).into()))
        .collect()
}

/// What can be started now.
fn choices(menu: PopupMenu, cx: &App) -> PopupMenu {
    let connections = State::global(cx).connections.read(cx);
    let name = active(cx).and_then(|id| Some((id, client(id, cx)?.1)));
    let menu = match name {
        Some((id, name)) => {
            let profile = connections.profile(id);
            let on = profile.map(|profile| match profile.name.is_empty() {
                true => profile.params.label(),
                false => profile.name.clone(),
            });
            let title = format!("{name} on {}", on.unwrap_or_default());
            menu.item(
                PopupMenuItem::new(title)
                    .on_click(move |_, window, cx| super::open(Some(id), window, cx)),
            )
        }
        None => menu,
    };
    menu.item(PopupMenuItem::new("Shell").on_click(|_, window, cx| super::open(None, window, cx)))
}

impl Focusable for Terminals {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.open.get(self.shown) {
            Some(open) => open.view.focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl Tool for Terminals {
    const ID: &'static str = "terminal";
    const TITLE: &'static str = "Terminal";
    const PLACEMENT: DockPlacement = DockPlacement::Bottom;
    const OFFERED: bool = true;
    const SIZE: Pixels = px(320.);
    const SHORTCUT: Option<&'static str> = Some("ctrl-`");

    fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        // The programs must not outlive us, nor the files with their passwords.
        cx.on_app_quit(|this, _| {
            this.open.clear();
            async {}
        })
        .detach();
        Self {
            open: Vec::new(),
            shown: 0,
            focus: cx.focus_handle(),
        }
    }
}

impl Render for Terminals {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = v_flex().size_full();
        let Some(open) = self.open.get(self.shown) else {
            return this.track_focus(&self.focus).child(self.empty(cx));
        };
        let view = open.view.clone();
        let note = Self::note(open, cx);
        let ending = self.ending(open, cx);
        let screen = div()
            .id("screen")
            .flex_1()
            .min_h_0()
            .mx(size(12.))
            .mb(size(12.))
            .rounded(size(14.))
            .overflow_hidden()
            .child(view.clone())
            .context_menu(move |menu, _, cx| {
                let has_selection = view.read(cx).session.read(cx).selected_text().is_some();
                let entry =
                    |title: &'static str,
                     act: fn(&mut TerminalView, &mut Context<TerminalView>)| {
                        let view = view.clone();
                        PopupMenuItem::new(title).on_click(move |_, _, cx| view.update(cx, act))
                    };
                let with = |title: &'static str, id: &'static str| {
                    PopupMenuItem::new(title).action(Box::new(RunCommand { id }))
                };
                menu.item(with("Copy", "terminal.copy").disabled(!has_selection))
                    .item(with("Paste", "terminal.paste"))
                    .separator()
                    .item(entry("Select everything", TerminalView::select_all))
                    .item(entry("Clear", TerminalView::clear))
            });
        this.child(self.tabs(cx))
            .children(note)
            .child(screen)
            .children(ending)
    }
}
