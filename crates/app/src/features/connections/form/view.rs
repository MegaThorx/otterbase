//! What the dialog looks like.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        tab::TabBar,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{ConnectionColor, Environment, Remember, TlsMode, driver};
use uuid::Uuid;

use super::{ConnectionForm, Page, Test};
use crate::{state::connections::Connections, ui};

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

const COLORS: [(ConnectionColor, &str); 7] = [
    (ConnectionColor::Red, "Red"),
    (ConnectionColor::Orange, "Orange"),
    (ConnectionColor::Yellow, "Yellow"),
    (ConnectionColor::Green, "Green"),
    (ConnectionColor::Blue, "Blue"),
    (ConnectionColor::Purple, "Purple"),
    (ConnectionColor::Gray, "Gray"),
];

const LABEL_WIDTH: Pixels = px(130.);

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

fn row(label: &'static str, field: impl IntoElement) -> Div {
    h_flex()
        .gap_3()
        .items_center()
        .child(div().w(LABEL_WIDTH).flex_shrink_0().text_sm().child(label))
        .child(div().flex_1().min_w_0().child(field))
}

/// Text below a field, in line with it.
fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .pl(LABEL_WIDTH + px(12.))
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn input(label: &'static str, state: &Entity<InputState>) -> Div {
    row(label, Input::new(state).aria_label(label))
}

fn secret(label: &'static str, state: &Entity<InputState>) -> Div {
    row(label, Input::new(state).aria_label(label).mask_toggle())
}

/// A path, with a button that asks the system for one.
fn file(label: &'static str, state: &Entity<InputState>) -> Div {
    row(label, path(label, state))
}

fn path(label: &'static str, state: &Entity<InputState>) -> Input {
    let picked = state.clone();
    let choose = Button::new((label, state.entity_id()))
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
    Input::new(state).aria_label(label).suffix(choose)
}

impl ConnectionForm {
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
        let address = h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.host).aria_label("Host")),
            )
            .child(div().text_sm().child("Port"))
            .child(
                div()
                    .w(px(90.))
                    .child(Input::new(&self.port).aria_label("Port")),
            );
        v_flex()
            .gap_2()
            .child(row("Type", self.driver.field("Type of database")))
            .child(input("Name", &self.name))
            .map(|this| match self.is_file() {
                true => this.children(self.place(cx)),
                false => this
                    .child(row("Host", address))
                    .child(input("Database", &self.database))
                    .child(input("User", &self.user))
                    .child(secret("Password", &self.password))
                    .children(self.leads_elsewhere(cx).then(|| {
                        hint(
                            "This leads to another server or user, so a saved password isn't used.",
                            cx,
                        )
                    }))
                    .child(row("Keep passwords", self.remember.field("Keep passwords"))),
            })
            .child(row("Environment", self.environment.field("Environment")))
            .children(marks.map(|text| hint(text, cx)))
            .child(row("Folder", self.folder.field("Folder")))
            .child(row("Color", self.colors(cx)))
            .child(row(
                "",
                ui::checkbox("read-only", "Read-only: refuse every change")
                    .checked(self.read_only)
                    .on_click(cx.listener(|this, checked, _, cx| {
                        this.read_only = *checked;
                        cx.notify();
                    })),
            ))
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
            let create = Button::new("create-file")
                .label("New file…")
                .outline()
                .on_click(cx.listener(|this, _, window, cx| this.create_file(window, cx)));
            let field = h_flex()
                .gap_2()
                .child(div().flex_1().min_w_0().child(path("File", &self.file)))
                .child(create);
            rows.push(row("File", field));
        }
        rows.push(row("", in_memory));
        rows
    }

    fn attached(&self, cx: &mut Context<Self>) -> Div {
        let entries = self.attached.iter().map(|attached| {
            let id = attached.id;
            h_flex()
                .gap_2()
                .child(
                    div()
                        .w(px(150.))
                        .flex_shrink_0()
                        .child(Input::new(&attached.name).aria_label("Name")),
                )
                .child(div().flex_1().min_w_0().child(path("File", &attached.file)))
                .child(
                    Button::new(("detach", id))
                        .icon(IconName::Trash)
                        .ghost()
                        .tooltip("Remove")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.attached.retain(|attached| attached.id != id);
                            cx.notify();
                        })),
                )
        });
        let text = "Each file here is a schema of its own, next to main. Queries can use tables \
                    of several files.";
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
            .children(entries.collect::<Vec<_>>())
            .child(
                h_flex().child(
                    Button::new("attach")
                        .label("Attach a database")
                        .icon(IconName::Plus)
                        .outline()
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
            .gap_2()
            .child(input("Busy timeout", &self.busy_timeout))
            .child(hint(
                "Seconds to wait while another program has the file locked.",
                cx,
            ))
            .child(row(
                "",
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
                this.child(row(
                    "",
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
        h_flex().gap_1p5().children(options.map(|(color, name)| {
            let selected = self.color == color;
            let theme = cx.theme();
            let edge = match selected {
                true => theme.foreground,
                false => gpui_kit::transparent_black(),
            };
            let dot = div().size_4().rounded_full().map(|this| match color {
                Some(color) => this.bg(ui::connection_color(color, cx)),
                None => this.border_1().border_color(theme.muted_foreground),
            });
            div()
                .id(name)
                .p(px(3.))
                .rounded_full()
                .border_2()
                .border_color(edge)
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
            .gap_2()
            .child(row("Encryption", self.tls_mode.field("Encryption")))
            .children(meaning.map(|(_, _, text)| hint(*text, cx)));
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
            [row("", field), hint(text, cx)]
        });
        let page = page.children(trust.into_iter().flatten());
        if mode == TlsMode::Disable {
            return page;
        }
        page.child(file("CA file", &self.ca_file))
            .child(hint("Write “system” to trust what your system trusts.", cx))
            .child(file("Client certificate", &self.certificate_file))
            .child(file("Client key", &self.key_file))
            .child(secret("Key passphrase", &self.key_passphrase))
            .child(file("Revocation list", &self.crl_file))
    }

    fn ssh(&self, cx: &mut Context<Self>) -> Div {
        let page = v_flex().gap_2().child(
            ui::checkbox("use-ssh", "Connect through an SSH server")
                .checked(self.use_ssh)
                .on_click(cx.listener(|this, checked, _, cx| {
                    this.use_ssh = *checked;
                    cx.notify();
                })),
        );
        if !self.use_ssh {
            return page.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("For databases that can only be reached from another machine."),
            );
        }
        let address = h_flex()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.ssh_host).aria_label("SSH server")),
            )
            .child(div().text_sm().child("Port"))
            .child(
                div()
                    .w(px(90.))
                    .child(Input::new(&self.ssh_port).aria_label("SSH port")),
            );
        page.child(row("SSH server", address))
            .child(input("SSH user", &self.ssh_user))
            .child(file("SSH key", &self.ssh_key_file))
            .child(input("Jump hosts", &self.jump_hosts))
            .child(hint("Passed in this order, before the SSH server.", cx))
            .child(hint(
                "Your own ssh does the work, so ~/.ssh/config, agents, and security keys \
                 apply. Otterbase asks when ssh needs a password.",
                cx,
            ))
    }

    fn options(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap_2()
            .child(input("Connect timeout", &self.connect_timeout))
            .child(hint("Seconds for each host. 0 waits forever.", cx))
            .child(input("Keepalive", &self.keepalive))
            .child(hint(
                "Seconds of silence before the network is checked. 0 turns it off.",
                cx,
            ))
            .when(self.has_options(), |this| {
                this.child(input("Other parameters", &self.options))
                    .child(hint("As name=value, separated by spaces.", cx))
            })
    }

    /// What went wrong, or how the test went.
    pub(super) fn message(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let theme = cx.theme();
        let (icon, color, text) = match (&self.error, &self.test) {
            (Some(error), _) | (None, Some(Test::Failed(error))) => {
                (IconName::CircleX, theme.danger, error)
            }
            (None, Some(Test::Passed(text))) => (IconName::CircleCheck, theme.success, text),
            (None, Some(Test::Running(_)) | None) => return None,
        };
        let message = h_flex()
            .id("message")
            .max_h(px(110.))
            .overflow_y_scroll()
            .gap_2()
            .items_start()
            .text_sm()
            .child(Icon::new(icon).small().mt_0p5().text_color(color))
            .child(div().flex_1().min_w_0().child(text.clone()));
        Some(message)
    }
}

impl Render for ConnectionForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = self.pages();
        let selected = pages.iter().position(|(page, _)| *page == self.page);
        let page = match self.page {
            Page::General => self.general(cx),
            Page::Encryption => self.encryption(cx),
            Page::Ssh => self.ssh(cx),
            Page::Attached => self.attached(cx),
            Page::Options if self.is_file() => self.file_options(cx),
            Page::Options => self.options(cx),
        };
        v_flex()
            .gap_3()
            .child(input("Paste a URL", &self.url))
            .child(
                TabBar::new("pages")
                    .underline()
                    .selected_index(selected.unwrap_or(0))
                    .children(pages.iter().map(|(_, title)| *title))
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.page = pages[*ix].0;
                        cx.notify();
                    })),
            )
            // All pages are as tall as the tallest, so that nothing jumps.
            .child(page.min_h(px(446.)))
    }
}
