//! What the dialog looks like.

use gpui_kit::{
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        Icon, Sizable as _,
        button::ButtonVariants as _,
        h_flex,
        input::{Input, InputState},
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{ConnectionColor, Environment, Remember, TlsMode, driver};
use uuid::Uuid;

use super::{ConnectionForm, Page, Test};
use crate::{
    state::connections::Connections,
    ui::{self, ActiveLook as _, Letters as _, NoteKind, size},
};

/// With what each means, from the least to the most safe.
pub const TLS_MODES: [(TlsMode, &str, &str); 5] = [
    (
        TlsMode::Disable,
        "Off",
        "Nothing is encrypted. Anyone on the way can read along.",
    ),
    (
        TlsMode::Prefer,
        "If possible",
        "Encrypted if the server offers it, and plain otherwise.",
    ),
    (
        TlsMode::Require,
        "Required",
        "Always encrypted. Nobody checks who the server is, unless there is a CA file.",
    ),
    (
        TlsMode::VerifyCa,
        "Verify the authority",
        "The server needs a certificate from the authority in the CA file.",
    ),
    (
        TlsMode::VerifyFull,
        "Verify the authority and the host",
        "The safest. The certificate must also be for the host you connect to.",
    ),
];

/// What the hint says about a mode that leaves the way to a far host open.
/// A little firmer where a mistake would hurt.
pub fn exposed_text(mode: TlsMode, environment: Environment) -> &'static str {
    let production = environment == Environment::Production;
    match (mode, production) {
        (TlsMode::Disable, false) => {
            "Anyone between you and this host can read and change what you send."
        }
        (TlsMode::Disable, true) => {
            "Anyone between you and this production host can read and change what you send."
        }
        (TlsMode::Prefer, false) => {
            "Somebody between you and this host could pose as the server, or turn encryption off."
        }
        (TlsMode::Prefer, true) => {
            "Somebody between you and this production host can pose as the server, or turn \
             encryption off."
        }
        (_, false) => "Somebody between you and this host could pose as the server.",
        (_, true) => "Somebody between you and this production host can pose as the server.",
    }
}

const COLORS: [(ConnectionColor, &str); 7] = [
    (ConnectionColor::Red, "Red"),
    (ConnectionColor::Orange, "Orange"),
    (ConnectionColor::Yellow, "Yellow"),
    (ConnectionColor::Green, "Green"),
    (ConnectionColor::Blue, "Blue"),
    (ConnectionColor::Purple, "Purple"),
    (ConnectionColor::Gray, "Gray"),
];

pub fn driver_choices() -> Vec<(&'static str, SharedString)> {
    let name = |id, name| match id {
        "mysql" => "MySQL or MariaDB",
        _ => name,
    };
    let drivers = driver::ALL.iter();
    drivers
        .map(|driver| (driver.id(), name(driver.id(), driver.name()).into()))
        .collect()
}

pub fn remember_choices(has_keychain: bool) -> Vec<(Remember, SharedString)> {
    let keychain = match has_keychain {
        true => "In the system keychain",
        false => "In the system keychain (none was found)",
    };
    vec![
        (Remember::Keychain, keychain.into()),
        (Remember::Session, "Until Otterbase quits".into()),
        (Remember::Never, "Never, ask each time".into()),
    ]
}

/// Every folder with its whole path, sorted by that.
pub fn folder_choices(connections: &Connections) -> Vec<(Option<Uuid>, SharedString)> {
    let path = |id: Uuid| {
        let mut names = Vec::new();
        let mut at = connections.folder(id);
        while let Some(folder) = at.filter(|_| names.len() < 100) {
            names.push(folder.name.as_str());
            at = folder.parent.and_then(|parent| connections.folder(parent));
        }
        names.reverse();
        names.join(" / ")
    };
    let mut choices: Vec<_> = connections
        .folders()
        .map(|folder| (Some(folder.id), SharedString::from(path(folder.id))))
        .collect();
    choices.sort_by_key(|(_, path)| path.to_lowercase());
    choices.insert(0, (None, "None".into()));
    choices
}

fn row(label: &'static str, field: impl IntoElement, cx: &App) -> Div {
    ui::form_row(label, field, cx)
}

/// Text below a field, in line with it.
fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .pl(size(144.))
        .small_text()
        .text_color(cx.look().quiet)
        .child(text.into())
}

/// Something without a label, in line with the fields.
fn indented(part: impl IntoElement) -> Div {
    div().pl(size(144.)).child(part)
}

fn input(label: &'static str, state: &Entity<InputState>, cx: &App) -> Div {
    row(label, ui::field(state, cx).aria_label(label), cx)
}

fn secret(label: &'static str, state: &Entity<InputState>, cx: &App) -> Div {
    let field = ui::field(state, cx).aria_label(label).mask_toggle();
    row(label, field, cx)
}

/// A path, with a button that asks the system for one.
fn file(label: &'static str, state: &Entity<InputState>, cx: &App) -> Div {
    row(label, path(label, state, cx), cx)
}

fn path(label: &'static str, state: &Entity<InputState>, cx: &App) -> Input {
    let picked = state.clone();
    let choose = ui::button((label, state.entity_id()))
        .icon(IconName::FolderOpen)
        .ghost()
        .xsmall()
        .tooltip("Choose a file")
        .on_click(move |_, window, cx| {
            let paths = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: None,
            });
            let picked = picked.clone();
            window
                .spawn(cx, async move |cx| {
                    let Ok(Ok(Some(paths))) = paths.await else {
                        return;
                    };
                    let Some(path) = paths.first() else {
                        return;
                    };
                    let path = path.to_string_lossy().into_owned();
                    let _ = cx.update(|window, cx| {
                        picked.update(cx, |input, cx| input.set_value(path, window, cx));
                    });
                })
                .detach();
        });
    ui::field(state, cx).aria_label(label).suffix(choose)
}

/// A host and its port.
fn address(
    labels: [&'static str; 2],
    host: &Entity<InputState>,
    port: &Entity<InputState>,
    cx: &App,
) -> Div {
    h_flex()
        .gap(size(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(ui::field(host, cx).aria_label(labels[0])),
        )
        .child(
            div()
                .w(size(76.))
                .flex_shrink_0()
                .child(ui::field(port, cx).aria_label(labels[1])),
        )
}

fn column() -> Div {
    v_flex().flex_1().min_w_0().gap(size(12.))
}

impl ConnectionForm {
    /// One tile for each kind of server.
    fn drivers(&self, cx: &mut Context<Self>) -> Div {
        let look = *cx.look();
        let chosen = self.driver.value(cx);
        let tiles = driver_choices().into_iter().map(|(id, name)| {
            let is_chosen = chosen == Some(id);
            v_flex()
                .id(id)
                .test_support()
                .flex_1()
                .h(size(72.))
                .items_center()
                .justify_center()
                .gap(size(6.))
                .rounded(size(16.))
                .border_2()
                .border_color(if is_chosen { look.accent } else { look.line })
                .when(is_chosen, |this| this.bg(look.chosen))
                .when(!is_chosen, |this| {
                    this.hover(move |this| this.bg(look.chosen.opacity(0.35)))
                })
                .body()
                .title_font()
                .font_weight(FontWeight::BOLD)
                .role(Role::RadioButton)
                .aria_label(name.clone())
                .aria_selected(is_chosen)
                .tab_index(0)
                .focus_visible(move |this| this.border_color(look.text))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.driver.select(id, window, cx);
                    // Those who watch it only hear of a click on the list.
                    let choice = this.driver.state().clone();
                    choice.update(cx, |_, cx| cx.notify());
                }))
                .child(
                    Icon::new(IconName::Database)
                        .size(size(20.))
                        .text_color(if is_chosen { look.text } else { look.quiet }),
                )
                .child(name)
        });
        h_flex().gap(size(10.)).children(tiles.collect::<Vec<_>>())
    }

    fn general(&self, cx: &mut Context<Self>) -> Div {
        let environment = self.environment.value(cx).unwrap_or_default();
        let marks = match environment {
            Environment::Production => {
                Some("Marked in red. Otterbase asks before it changes anything.")
            }
            Environment::Staging => {
                Some("Marked in yellow. Otterbase asks before it drops or empties anything.")
            }
            _ => None,
        };
        let left = column()
            .child(input("Name", &self.name, cx))
            .map(|this| match self.is_file() {
                true => this.children(self.place(cx)),
                false => this
                    .child(row(
                        "Host",
                        address(["Host", "Port"], &self.host, &self.port, cx),
                        cx,
                    ))
                    .child(input("Database", &self.database, cx))
                    .child(input("User", &self.user, cx))
                    .child(secret("Password", &self.password, cx))
                    .children(self.leads_elsewhere(cx).then(|| {
                        hint(
                            "This leads to another server or user, so a saved password isn't used.",
                            cx,
                        )
                    }))
                    .child(row("Keep it", self.remember.field("Keep passwords"), cx)),
            });
        let right = column()
            .child(row(
                "Environment",
                self.environment.field("Environment"),
                cx,
            ))
            .children(marks.map(|text| hint(text, cx)))
            .child(row("Color", self.colors(cx), cx))
            .child(row("Folder", self.folder.field("Folder"), cx))
            .when(!self.is_file(), |this| {
                this.child(self.mode(cx))
                    .children(self.exposed_hint(cx))
                    .child(indented(self.ssh_toggle(cx)))
                    .when(self.use_ssh, |this| {
                        this.child(input("SSH server", &self.ssh_host, cx))
                    })
            })
            .child(indented(ui::toggle(
                "read-only",
                "Read-only: refuse every change",
                self.read_only,
                self.switch(|this, on| this.read_only = on, cx),
            )));
        h_flex()
            .items_start()
            .gap(size(20.))
            .child(left)
            .child(right)
    }

    fn mode(&self, cx: &App) -> Div {
        row("Encryption", self.tls_mode.field("Encryption"), cx)
    }

    /// Says what the chosen encryption doesn't protect against, and offers the
    /// one that does. Only for a host on another network.
    fn exposed_hint(&self, cx: &mut Context<Self>) -> Option<Div> {
        let mode = self.exposed(cx)?;
        let look = *cx.look();
        let environment = self.environment.value(cx).unwrap_or_default();
        let color = match mode {
            TlsMode::Disable => look.danger,
            _ => look.warning,
        };
        let icon = Icon::new(IconName::TriangleAlert)
            .size(size(14.))
            .mt(size(1.))
            .flex_shrink_0()
            .text_color(color);
        let text = div()
            .flex_1()
            .min_w_0()
            .small_text()
            .text_color(look.quiet)
            .child(exposed_text(mode, environment));
        let verify = ui::plain_button("verify-server", "Verify the authority and the host")
            .on_click(cx.listener(|this, _, window, cx| this.verify_server(window, cx)));
        let hint = v_flex()
            .id("encryption-hint")
            .test_support()
            .gap(size(8.))
            .child(h_flex().items_start().gap(size(6.)).child(icon).child(text))
            .child(h_flex().child(verify));
        Some(indented(hint))
    }

    fn ssh_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        ui::toggle(
            "use-ssh",
            "Connect through an SSH server",
            self.use_ssh,
            self.switch(|this, on| this.use_ssh = on, cx),
        )
    }

    /// What a toggle does.
    fn switch(
        &self,
        change: fn(&mut Self, bool),
        cx: &Context<Self>,
    ) -> impl Fn(bool, &mut Window, &mut App) + use<> {
        let this = cx.weak_entity();
        move |on, _, cx| {
            let _ = this.update(cx, |this, cx| {
                change(this, on);
                cx.notify();
            });
        }
    }

    /// Where the file is.
    fn place(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let in_memory = ui::checkbox("in-memory", "Only in memory, gone after disconnecting")
            .checked(self.in_memory)
            .on_click(cx.listener(|this, checked, _, cx| {
                this.in_memory = *checked;
                (this.error, this.test) = (None, None);
                cx.notify();
            }));
        let mut rows = Vec::new();
        if !self.in_memory {
            let create = ui::plain_button("create-file", "New file…")
                .on_click(cx.listener(|this, _, window, cx| this.create_file(window, cx)));
            rows.push(file("File", &self.file, cx));
            rows.push(indented(h_flex().child(create)));
        }
        rows.push(indented(in_memory));
        rows
    }

    fn attached(&self, cx: &mut Context<Self>) -> Div {
        let entries = self.attached.iter().map(|attached| {
            let id = attached.id;
            h_flex()
                .gap(size(8.))
                .child(
                    div()
                        .w(size(150.))
                        .flex_shrink_0()
                        .child(ui::field(&attached.name, cx).aria_label("Name")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(path("File", &attached.file, cx)),
                )
                .child(
                    ui::icon_button(("detach", id), IconName::Trash, "Remove", cx).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.attached.retain(|attached| attached.id != id);
                            cx.notify();
                        }),
                    ),
                )
        });
        let text = "Each file here is a schema of its own, next to main. Queries can use tables \
                    of several files.";
        v_flex()
            .gap(size(10.))
            .child(div().body().text_color(cx.look().quiet).child(text))
            .children(entries.collect::<Vec<_>>())
            .child(
                h_flex().child(
                    ui::plain_button("attach", "Attach a database")
                        .icon(IconName::Plus)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.attach("", "", window, cx);
                            if let Some(last) = this.attached.last() {
                                last.name.update(cx, |input, cx| input.focus(window, cx));
                            }
                        })),
                ),
            )
    }

    fn file_options(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap(size(10.))
            .child(input("Busy timeout", &self.busy_timeout, cx))
            .child(hint(
                "Seconds to wait while another program has the file locked.",
                cx,
            ))
            .child(indented(
                ui::checkbox("foreign-keys", "Check foreign keys")
                    .checked(self.checks_keys)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.checks_keys = *checked;
                        cx.notify();
                    })),
            ))
            .child(hint(
                "SQLite leaves this to each program. Without it, changes can leave rows that \
                 refer to nothing.",
                cx,
            ))
            .when(!self.in_memory, |this| {
                this.child(indented(
                    ui::checkbox("never-changes", "Read without locks")
                        .checked(self.never_changes)
                        .on_click(cx.listener(|this, checked, _, cx| {
                            this.never_changes = *checked;
                            cx.notify();
                        })),
                ))
                .child(hint(
                    "Only for files that no program changes, such as those on a disk that can't \
                     be written. Otherwise results can be wrong.",
                    cx,
                ))
            })
    }

    fn colors(&self, cx: &mut Context<Self>) -> Div {
        let options =
            std::iter::once((None, "None")).chain(COLORS.map(|(color, name)| (Some(color), name)));
        h_flex().children(options.map(|(color, name)| {
            let selected = self.color == color;
            let look = *cx.look();
            let edge = match selected {
                true => look.text,
                false => gpui_kit::transparent_black(),
            };
            let dot = div()
                .size(size(18.))
                .rounded_full()
                .map(|this| match color {
                    Some(color) => this.bg(ui::connection_color(color, cx)),
                    None => this.border_1().border_color(look.quiet),
                });
            div()
                .id(name)
                .p(px(2.))
                .rounded_full()
                .border_2()
                .border_color(edge)
                .tab_index(0)
                .focus_visible(move |this| this.border_color(look.accent))
                .cursor_pointer()
                .role(Role::RadioButton)
                .aria_label(name)
                .aria_selected(selected)
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(name).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.color = color;
                    cx.notify();
                }))
                .child(dot)
        }))
    }

    fn encryption(&self, cx: &mut Context<Self>) -> Div {
        let mode = self.tls_mode.value(cx).unwrap_or_default();
        let meaning = TLS_MODES.iter().find(|(other, ..)| *other == mode);
        let page = v_flex()
            .gap(size(10.))
            .child(self.mode(cx))
            .children(meaning.map(|(_, _, text)| hint(*text, cx)))
            .children(self.exposed_hint(cx));
        let may_be_plain = matches!(mode, TlsMode::Disable | TlsMode::Prefer);
        let trust = self.trust_option().filter(|_| may_be_plain).map(|_| {
            let field = ui::checkbox("trust-server", "Send password without encryption")
                .checked(self.trusts_server)
                .on_click(cx.listener(|this, checked, _, cx| {
                    this.trusts_server = *checked;
                    cx.notify();
                }));
            let text = "Somebody between you and the server could then learn the password. \
                        It isn't needed on this computer or through SSH.";
            [indented(field), hint(text, cx)]
        });
        let page = page.children(trust.into_iter().flatten());
        if mode == TlsMode::Disable {
            return page;
        }
        page.child(file("CA file", &self.ca_file, cx))
            .child(hint("Write “system” to trust what your system trusts.", cx))
            .child(file("Client certificate", &self.certificate_file, cx))
            .child(file("Client key", &self.key_file, cx))
            .child(secret("Key passphrase", &self.key_passphrase, cx))
            .child(file("Revocation list", &self.crl_file, cx))
    }

    fn ssh(&self, cx: &mut Context<Self>) -> Div {
        let page = v_flex()
            .gap(size(10.))
            .child(h_flex().child(self.ssh_toggle(cx)));
        if !self.use_ssh {
            return page.child(
                div()
                    .body()
                    .text_color(cx.look().quiet)
                    .child("For databases that can only be reached from another machine."),
            );
        }
        page.child(row(
            "SSH server",
            address(
                ["SSH server", "SSH port"],
                &self.ssh_host,
                &self.ssh_port,
                cx,
            ),
            cx,
        ))
        .child(input("SSH user", &self.ssh_user, cx))
        .child(file("SSH key", &self.ssh_key_file, cx))
        .child(input("Jump hosts", &self.jump_hosts, cx))
        .child(hint("Passed in this order, before the SSH server.", cx))
        .child(hint(
            "Your own ssh does the work, so ~/.ssh/config, agents, and security keys apply. \
             Otterbase asks when ssh needs a password.",
            cx,
        ))
    }

    fn options(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap(size(10.))
            .child(input("Connect timeout", &self.connect_timeout, cx))
            .child(hint("Seconds for each host. 0 waits forever.", cx))
            .child(input("Keepalive", &self.keepalive, cx))
            .child(hint(
                "Seconds of silence before the network is checked. 0 turns it off.",
                cx,
            ))
            .when(self.has_options(), |this| {
                this.child(input("Other parameters", &self.options, cx))
                    .child(hint("As name=value, separated by spaces.", cx))
            })
    }

    /// What went wrong, or how the test went.
    pub(super) fn message(&self, cx: &App) -> Option<AnyElement> {
        let (kind, text) = match (&self.error, &self.test) {
            (Some(error), _) | (None, Some(Test::Failed(error))) => (NoteKind::Danger, error),
            (None, Some(Test::Passed(text))) => (NoteKind::Good, text),
            (None, Some(Test::Running(_)) | None) => return None,
        };
        let message = div()
            .id("message")
            .flex_shrink_0()
            .max_h(size(130.))
            .overflow_y_scroll()
            .px(size(24.))
            .pb(size(14.))
            .child(ui::note(kind, text.clone(), cx));
        Some(message.into_any_element())
    }
}

impl Render for ConnectionForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = self.pages();
        let page = match self.page {
            Page::General => self.general(cx),
            Page::Encryption => self.encryption(cx),
            Page::Ssh => self.ssh(cx),
            Page::Attached => self.attached(cx),
            Page::Options if self.is_file() => self.file_options(cx),
            Page::Options => self.options(cx),
        };
        let this = cx.weak_entity();
        v_flex()
            // Room for what is drawn around a field that has the focus.
            .pt(size(4.))
            .gap(size(16.))
            .when(self.shows_url, |this| {
                this.child(input("Paste a URL", &self.url, cx))
            })
            .child(self.drivers(cx))
            .child(h_flex().child(ui::segments(
                "pages",
                pages.iter().map(|(_, title)| *title),
                pages.iter().position(|(page, _)| *page == self.page),
                move |ix, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.page = pages[ix].0;
                        cx.notify();
                    });
                },
            )))
            .child(page)
    }
}
