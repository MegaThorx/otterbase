//! How mail is sent. Without this, none ever is.

use gpui_kit::{
    component::{
        Disableable as _, Sizable as _, WindowExt as _,
        button::Button,
        h_flex,
        input::{Input, InputEvent, InputState},
        setting::{NumberFieldOptions, SettingField, SettingItem},
        spinner::Spinner,
        v_flex,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    Password,
    mail::{Mail, MailSecurity, MailServer, read_addresses, send},
};

use crate::{
    features::transfer::parts::{self, hint, input, row},
    registry::{Registry, Setting, SettingRow, number},
    schedule::{MAIL_LIMIT, MAIL_LIMIT_DEFAULT, MAIL_SERVER},
    state::State,
    ui::{self, Choice},
};

static SERVER: Setting<Option<MailServer>> = Setting::new(MAIL_SERVER, None);
static LIMIT: Setting<u32> = Setting::new(MAIL_LIMIT, MAIL_LIMIT_DEFAULT);

pub fn register(registry: &mut Registry) {
    registry.setting(SettingRow::new("Mail", |_| {
        let field = SettingField::render(|_, _, cx| {
            let server = SERVER.get(cx);
            let label = server.map_or("Set up…".to_owned(), |server| format!("{}…", server.host));
            Button::new("mail-server")
                .label(label)
                .small()
                .on_click(|_, window, cx| show(window, cx))
        });
        SettingItem::new("Mail server", field).description(
            "Scheduled jobs send their results through it. Without one, nothing is ever sent.",
        )
    }));
    registry.setting(SettingRow::new("Mail", |_| {
        number(
            &LIMIT,
            "Largest attachment (MB)",
            "Files above this stay out of the mail, which then says where they are.",
            NumberFieldOptions {
                min: 1.,
                max: 100.,
                step: 1.,
            },
        )
    }));
}

pub fn is_set_up(cx: &App) -> bool {
    SERVER.get(cx).is_some()
}

struct MailForm {
    host: Entity<InputState>,
    port: Entity<InputState>,
    security: Choice<MailSecurity>,
    /// To see which port was the usual one.
    was: MailSecurity,
    user: Entity<InputState>,
    password: Entity<InputState>,
    /// Whether there is one in the keychain for what was saved.
    has_password: bool,
    from: Entity<InputState>,
    to: Entity<InputState>,
    error: Option<SharedString>,
    sent: Option<SharedString>,
    working: Option<Task<()>>,
    dialog: Option<gpui_kit::component::dialog::DialogId>,
    _changes: Vec<Subscription>,
}

pub fn show(window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| MailForm::new(window, cx));
    let host = form.read(cx).host.clone();
    let shown = form.clone();
    let id = window.open_dialog(cx, move |dialog, _, _| {
        let submitted = shown.clone();
        dialog
            .title("Mail server")
            .w(px(520.))
            .overlay_closable(false)
            .child(shown.clone())
            .footer(ui::dialog_footer("Save"))
            .on_ok(move |_, window, cx| {
                submitted.update(cx, |form, cx| form.submit(window, cx));
                false
            })
    });
    form.update(cx, |form, _| form.dialog = Some(id));
    host.update(cx, |host, cx| host.focus(window, cx));
    ui::hold_focus(window, cx);
}

impl MailForm {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let server = SERVER.get(cx);
        let is_new = server.is_none();
        let server = server.unwrap_or_default();
        let port = match server.port {
            0 => server.security.usual_port(),
            port => port,
        };
        let mut field = |text: String, placeholder: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(text)
            })
        };
        let host = field(server.host.clone(), "smtp.example.com");
        let port = field(port.to_string(), "465");
        let user = field(server.user.clone(), "None");
        let from = field(server.from.clone(), "you@example.com");
        let to = field(String::new(), "you@example.com");
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let options = [
            (MailSecurity::Tls, "TLS"),
            (MailSecurity::StartTls, "STARTTLS"),
            (MailSecurity::None, "None"),
        ];
        let options = options.map(|(value, name)| (value, name.into()));
        let security = Choice::new(options, window, cx);
        security.select(server.security, window, cx);
        let mut changes = vec![
            cx.observe_in(security.state(), window, |this, _, window, cx| {
                let security = this.security.value(cx).unwrap_or_default();
                let port = parts::text(&this.port, cx);
                if security != this.was && port == Some(this.was.usual_port().to_string()) {
                    parts::set(&this.port, security.usual_port().to_string(), window, cx);
                }
                this.was = security;
                cx.notify();
            }),
        ];
        for input in [&host, &port, &user, &password, &from, &to] {
            changes.push(cx.subscribe(input, |this: &mut Self, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    (this.error, this.sent) = (None, None);
                    cx.notify();
                }
            }));
        }
        if !is_new && !server.user.is_empty() {
            let vault = State::global(cx).connections.read(cx).vault();
            let target = server.password_target();
            let known = cx.background_spawn(async move {
                vault
                    .mail_password(&target)
                    .is_ok_and(|known| known.is_some())
            });
            cx.spawn(async move |this, cx| {
                let known = known.await;
                let _ = this.update(cx, |this, cx| {
                    this.has_password = known;
                    cx.notify();
                });
            })
            .detach();
        }
        Self {
            was: server.security,
            host,
            port,
            security,
            user,
            password,
            has_password: false,
            from,
            to,
            error: None,
            sent: None,
            working: None,
            dialog: None,
            _changes: changes,
        }
    }

    fn server(&self, cx: &App) -> Result<MailServer, SharedString> {
        let text = |input| parts::text(input, cx).unwrap_or_default();
        let server = MailServer {
            host: text(&self.host),
            port: text(&self.port).parse().unwrap_or(0),
            security: self.security.value(cx).unwrap_or_default(),
            user: text(&self.user),
            from: text(&self.from),
        };
        match server.problem() {
            Some(problem) => Err(problem.into()),
            None => Ok(server),
        }
    }

    /// `None` if the user didn't type one.
    fn typed(&self, cx: &App) -> Option<Password> {
        let typed = self.password.read(cx).value();
        (!typed.is_empty()).then(|| Password::new(typed.to_string()))
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        (self.error, self.sent) = (None, None);
        cx.notify();
        let checked = self.server(cx).and_then(|server| {
            let to = read_addresses(&self.to.read(cx).value()).map_err(SharedString::from)?;
            match to.is_empty() {
                true => Err("Enter who gets the test mail.".into()),
                false => Ok((server, to)),
            }
        });
        let (server, to) = match checked {
            Ok(checked) => checked,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };
        let vault = State::global(cx).connections.read(cx).vault();
        let typed = self.typed(cx);
        let work = cx.background_spawn(async move {
            let password = match typed {
                None if !server.user.is_empty() => vault
                    .mail_password(&server.password_target())
                    .map_err(|error| error.to_string())?,
                typed => typed,
            };
            let mail = Mail {
                to,
                subject: "Test mail from Otterbase".into(),
                text: "It works. Scheduled jobs can send their results this way.\n".into(),
                files: Vec::new(),
            };
            send(&server, password.as_ref(), &mail)
        });
        self.working = Some(cx.spawn(async move |this, cx| {
            let sent = work.await;
            let _ = this.update(cx, |this, cx| {
                this.working = None;
                match sent {
                    Ok(()) => this.sent = Some("The server took the mail.".into()),
                    Err(error) => this.error = Some(error.into()),
                }
                cx.notify();
            });
        }));
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        if self.working.is_some() {
            return;
        }
        (self.error, self.sent) = (None, None);
        let is_empty = parts::text(&self.host, cx).is_none();
        let server = match (is_empty, self.server(cx)) {
            // Without a server, nothing is sent any more.
            (true, _) => None,
            (_, Ok(server)) => Some(server),
            (_, Err(error)) => {
                self.error = Some(error);
                return;
            }
        };
        let typed = self.typed(cx);
        let vault = State::global(cx).connections.read(cx).vault();
        let kept = server.clone();
        let work = cx.background_spawn(async move {
            let Some(server) = kept.filter(|server| !server.user.is_empty()) else {
                return vault.keep_mail_password("", None);
            };
            match typed {
                Some(password) => {
                    vault.keep_mail_password(&server.password_target(), Some(&password))
                }
                None => Ok(()),
            }
        });
        self.working = Some(cx.spawn_in(window, async move |this, cx| {
            let kept = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.working = None;
                cx.notify();
                // Without a user there is no password that has to be kept.
                let needs_it = server
                    .as_ref()
                    .is_some_and(|server| !server.user.is_empty());
                if let (Err(error), true) = (kept, needs_it) {
                    this.error = Some(format!("The password can't be kept. {error}").into());
                    return;
                }
                SERVER.set(server, cx);
                if let Some(dialog) = this.dialog {
                    window.defer(cx, move |window, cx| window.close_dialog_by_id(dialog, cx));
                }
            });
        }));
    }
}

impl Render for MailForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_open = self.security.value(cx) == Some(MailSecurity::None);
        let has_user = parts::text(&self.user, cx).is_some();
        let password = Input::new(&self.password).small().aria_label("Password");
        let status = match (&self.sent, self.working.is_some()) {
            (_, true) => h_flex().min_h(px(22.)).child(Spinner::new().small()),
            (Some(sent), _) => h_flex().min_h(px(22.)).text_sm().child(sent.clone()),
            _ => parts::problem(self.error.clone(), cx),
        };
        v_flex()
            .gap_2()
            .child(input("Server", &self.host))
            .child(row("Encryption", self.security.field("Encryption").small()))
            .when(is_open, |this| {
                this.child(hint("Everybody on the way can read these mails.", cx))
            })
            .child(input("Port", &self.port))
            .child(input("User", &self.user))
            .when(has_user, |this| {
                this.child(row("Password", password)).child(hint(
                    match self.has_password {
                        true => "One is in the keychain. Leave this empty to keep it.",
                        false => "It goes into the keychain of your system.",
                    },
                    cx,
                ))
            })
            .child(input("From", &self.from))
            .child(row(
                "Test",
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.to).small().aria_label("Test mail to")),
                    )
                    .child(
                        Button::new("test-mail")
                            .label("Send a test mail")
                            .small()
                            .disabled(self.working.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.test(cx))),
                    ),
            ))
            .child(status)
    }
}
