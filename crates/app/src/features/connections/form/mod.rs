//! The drawer with everything about one connection.

#[cfg(test)]
mod drawer_tests;
mod view;

use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, WindowExt as _,
        dialog::DialogAction,
        h_flex,
        input::{InputEvent, InputState},
        spinner::Spinner,
    },
    prelude::*,
    *,
};
use otterbase_core::{
    ConnectionColor, ConnectionParams, ConnectionProfile, Credentials, Driver, Environment,
    HostPort, Password, Remember, SshSettings, TlsMode, TlsSettings, driver, file_options,
    is_remote_host, parse_url,
};
use uuid::Uuid;

use super::status::encryption_text;
use crate::{
    state::State,
    ui::{self, Choice, ENVIRONMENTS, size},
};

/// What the dialog is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Add,
    /// It was opened from a URL and isn't in the list yet.
    Keep,
    Edit,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    General,
    Encryption,
    Ssh,
    Attached,
    Options,
}

const PAGES: [(Page, &str); 4] = [
    (Page::General, "General"),
    (Page::Encryption, "Encryption"),
    (Page::Ssh, "SSH tunnel"),
    (Page::Options, "Options"),
];

/// Where the database is a file.
const FILE_PAGES: [(Page, &str); 3] = [
    (Page::General, "General"),
    (Page::Attached, "Attached databases"),
    (Page::Options, "Options"),
];

/// Another file that every session opens as well.
struct Attached {
    id: usize,
    name: Entity<InputState>,
    file: Entity<InputState>,
}

/// How a test went.
enum Test {
    Running(#[allow(dead_code, reason = "dropping it stops the test")] Task<()>),
    Passed(SharedString),
    Failed(SharedString),
}

struct ConnectionForm {
    /// Everything the dialog has no field for stays as it was.
    profile: ConnectionProfile,
    page: Page,
    /// By [`Driver::id`](otterbase_core::Driver::id).
    driver: Choice<&'static str>,
    url: Entity<InputState>,
    shows_url: bool,
    name: Entity<InputState>,
    file: Entity<InputState>,
    in_memory: bool,
    attached: Vec<Attached>,
    busy_timeout: Entity<InputState>,
    checks_keys: bool,
    /// Nobody changes the file, so it can be read without locks.
    never_changes: bool,
    host: Entity<InputState>,
    port: Entity<InputState>,
    database: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    remember: Choice<Remember>,
    environment: Choice<Environment>,
    folder: Choice<Option<Uuid>>,
    color: Option<ConnectionColor>,
    read_only: bool,
    tls_mode: Choice<TlsMode>,
    ca_file: Entity<InputState>,
    certificate_file: Entity<InputState>,
    key_file: Entity<InputState>,
    key_passphrase: Entity<InputState>,
    crl_file: Entity<InputState>,
    /// See [`Driver::trust_option`](otterbase_core::Driver::trust_option).
    trusts_server: bool,
    use_ssh: bool,
    ssh_host: Entity<InputState>,
    ssh_port: Entity<InputState>,
    ssh_user: Entity<InputState>,
    ssh_key_file: Entity<InputState>,
    jump_hosts: Entity<InputState>,
    connect_timeout: Entity<InputState>,
    keepalive: Entity<InputState>,
    options: Entity<InputState>,
    error: Option<SharedString>,
    test: Option<Test>,
    _subscriptions: Vec<Subscription>,
}

/// Asks for a new connection.
pub fn add(window: &mut Window, cx: &mut App) {
    add_to(None, window, cx);
}

pub fn add_to(folder: Option<Uuid>, window: &mut Window, cx: &mut App) {
    let first = driver::ALL[0];
    let params = ConnectionParams {
        driver: first.id().into(),
        host: "localhost".into(),
        port: first.default_port().unwrap_or_default(),
        ..ConnectionParams::default()
    };
    let mut profile = ConnectionProfile::new(params);
    profile.name = String::new();
    profile.folder = folder;
    if State::global(cx).connections.read(cx).has_keychain() {
        profile.remember = Remember::Keychain;
    }
    show(Purpose::Add, profile, window, cx);
}

pub fn edit(id: Uuid, window: &mut Window, cx: &mut App) {
    let connections = State::global(cx).connections.read(cx);
    // Another database of the same server is as the connection itself is.
    let id = connections.base(id);
    let Some(profile) = connections.profile(id).cloned() else {
        return;
    };
    let purpose = match connections.is_temporary(id) {
        true => Purpose::Keep,
        false => Purpose::Edit,
    };
    show(purpose, profile, window, cx);
}

/// Opens the dialog with a copy. Its passwords aren't copied.
pub fn duplicate(id: Uuid, window: &mut Window, cx: &mut App) {
    let connections = State::global(cx).connections.read(cx);
    let Some(mut profile) = connections.profile(id).cloned() else {
        return;
    };
    profile.id = Uuid::new_v4();
    profile.name = format!("{} (copy)", profile.name);
    show(Purpose::Add, profile, window, cx);
}

fn show(purpose: Purpose, profile: ConnectionProfile, window: &mut Window, cx: &mut App) {
    let title = match purpose {
        Purpose::Add => "Add connection",
        Purpose::Keep => "Save connection",
        Purpose::Edit => "Edit connection",
    };
    let about = profile.name.clone();
    let form = cx.new(|cx| ConnectionForm::new(purpose, profile, window, cx));
    let start = match purpose {
        Purpose::Add => form.read(cx).url.clone(),
        Purpose::Keep | Purpose::Edit => form.read(cx).name.clone(),
    };
    let (submitted, noted) = (form.clone(), form.clone());
    let (left, right) = (form.clone(), form.clone());
    let drawer = ui::Drawer::new(title, move |_, _| form.clone())
        .about(about)
        .stays()
        .above_buttons(move |_, cx| {
            let message = noted.read(cx).message(cx);
            message.unwrap_or_else(|| div().into_any_element())
        })
        .left(move |_, cx| paste_button(&left, cx))
        .buttons(move |_, cx| buttons(&right, cx))
        .on_ok(move |_, cx| submitted.update(cx, |form, cx| form.submit(true, cx)));
    ui::open_drawer(drawer, window, cx);
    start.update(cx, |input, cx| input.focus(window, cx));
    ui::hold_focus(window, cx);
}

/// Brings in the field for a URL, where it isn't there from the start.
fn paste_button(form: &Entity<ConnectionForm>, cx: &App) -> Div {
    let pasted = form.clone();
    div().when(!form.read(cx).shows_url, |this| {
        this.child(
            ui::ghost_button("paste-url", "Paste a URL")
                .icon(IconName::Link)
                .on_click(move |_, window, cx| {
                    pasted.update(cx, |form, cx| {
                        form.shows_url = true;
                        form.url.update(cx, |url, cx| url.focus(window, cx));
                        cx.notify();
                    });
                }),
        )
    })
}

fn buttons(form: &Entity<ConnectionForm>, cx: &App) -> Div {
    let testing = matches!(form.read(cx).test, Some(Test::Running(_)));
    let (tested, saved) = (form.clone(), form.clone());
    h_flex()
        .gap(size(8.))
        .when(testing, |this| this.child(Spinner::new()))
        .child(
            ui::plain_button("test", "Test")
                .disabled(testing)
                .on_click(move |_, _, cx| tested.update(cx, ConnectionForm::test)),
        )
        .child(
            ui::plain_button("save", "Save").on_click(move |_, window, cx| {
                if saved.update(cx, |form, cx| form.submit(false, cx)) {
                    window.close_dialog(cx);
                }
            }),
        )
        .child(DialogAction::new().child(ui::primary_button("ok", "Save and connect")))
}

/// Where `libpq` looks for a file.
macro_rules! libpq_file {
    ($name:literal) => {
        if cfg!(windows) {
            concat!(r"%APPDATA%\postgresql\", $name, ", if it exists")
        } else {
            concat!("~/.postgresql/", $name, ", if it exists")
        }
    };
}

/// What an empty field stands for, which depends on the kind of server.
struct Defaults {
    database: &'static str,
    ca_file: &'static str,
    certificate_file: &'static str,
    key_file: &'static str,
    crl_file: &'static str,
}

impl Defaults {
    fn of(driver: &str) -> Self {
        match driver {
            "postgres" => Self {
                database: "Same as the user",
                ca_file: libpq_file!("root.crt"),
                certificate_file: libpq_file!("postgresql.crt"),
                key_file: libpq_file!("postgresql.key"),
                crl_file: libpq_file!("root.crl"),
            },
            _ => Self {
                database: "None",
                ca_file: "None",
                certificate_file: "None",
                key_file: "None",
                crl_file: "None",
            },
        }
    }
}

impl ConnectionForm {
    fn new(
        purpose: Purpose,
        profile: ConnectionProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let connections = State::global(cx).connections.clone();
        let has_keychain = connections.read(cx).has_keychain();
        let folders = view::folder_choices(connections.read(cx));
        let url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("postgres://user@localhost/database, mysql://…, or a path")
        });
        let mut empty = |placeholder: &'static str, secret: bool| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .masked(secret)
            })
        };
        let unchanged = match purpose {
            Purpose::Add => "Asked for when needed",
            Purpose::Keep | Purpose::Edit => "Unchanged",
        };
        let mut this = Self {
            page: Page::General,
            shows_url: purpose == Purpose::Add,
            name: empty("Same as the server or file", false),
            file: empty("The whole path", false),
            in_memory: false,
            attached: Vec::new(),
            busy_timeout: empty("5", false),
            checks_keys: true,
            never_changes: false,
            host: empty("localhost", false),
            port: empty("", false),
            database: empty("", false),
            user: empty("Your system user", false),
            password: empty(unchanged, true),
            ca_file: empty("", false),
            certificate_file: empty("", false),
            key_file: empty("", false),
            key_passphrase: empty(unchanged, true),
            crl_file: empty("", false),
            ssh_host: empty("A host name, or an alias from ~/.ssh/config", false),
            ssh_port: empty("22", false),
            ssh_user: empty("As in ~/.ssh/config", false),
            ssh_key_file: empty("Your agent and the usual keys", false),
            jump_hosts: empty("user@first.example.com, second.example.com", false),
            connect_timeout: empty("10", false),
            keepalive: empty("60", false),
            options: empty("application_name=reports", false),
            driver: Choice::new(view::driver_choices(), window, cx),
            remember: Choice::new(view::remember_choices(has_keychain), window, cx),
            environment: Choice::new(
                ENVIRONMENTS.map(|e| (e, ui::environment_name(e).into())),
                window,
                cx,
            ),
            folder: Choice::new(folders, window, cx),
            tls_mode: Choice::new(view::TLS_MODES.map(|(m, t, _)| (m, t.into())), window, cx),
            color: None,
            read_only: false,
            trusts_server: false,
            use_ssh: false,
            error: None,
            test: None,
            _subscriptions: vec![
                cx.subscribe_in(&url, window, |this, url, event, window, cx| {
                    match event {
                        InputEvent::Change => this.read_url(window, cx),
                        // Its parts are in the fields now, and a password in it
                        // must not stay readable.
                        InputEvent::Blur if this.error.is_none() => {
                            url.update(cx, |url, cx| url.set_value("", window, cx));
                        }
                        _ => {}
                    }
                }),
            ],
            url,
            profile,
        };
        let hears = [
            &this.file,
            &this.host,
            &this.port,
            &this.database,
            &this.user,
            &this.password,
        ];
        // An old result says nothing about new values.
        let more = hears.map(|input| {
            cx.subscribe(input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    (this.test, this.error) = (None, None);
                    cx.notify();
                }
            })
        });
        this._subscriptions.extend(more);
        let choice = this.tls_mode.state().clone();
        this._subscriptions
            .push(cx.observe(&choice, |_, _, cx| cx.notify()));
        // The hint about encryption depends on these as well.
        let choice = this.environment.state().clone();
        this._subscriptions
            .push(cx.observe(&choice, |_, _, cx| cx.notify()));
        let authority = cx.subscribe(&this.ca_file, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        this._subscriptions.push(authority);
        let choice = this.driver.state().clone();
        this._subscriptions
            .push(cx.observe_in(&choice, window, |this, _, window, cx| {
                this.change_driver(window, cx);
            }));
        this.fill(window, cx);
        this
    }

    /// Takes over which kind of server was picked.
    fn change_driver(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let old = driver::by_id(&self.profile.params.driver);
        let new = self.driver.value(cx).and_then(driver::by_id);
        // What an unknown driver has saved is left alone.
        let (Some(old), Some(new)) = (old, new) else {
            return;
        };
        if old.id() == new.id() {
            return;
        }
        let params = &mut self.profile.params;
        params.driver = new.id().into();
        params.options.clear();
        params.file.clear();
        self.trusts_server = false;
        self.page = Page::General;
        self.options
            .update(cx, |options, cx| options.set_value("", window, cx));
        let port = self.port.read(cx).value();
        let usual = |driver: &dyn Driver| driver.default_port().map(|port| port.to_string());
        if Some(port.trim()) == usual(old).as_deref() || port.trim().is_empty() {
            let port = usual(new).unwrap_or_default();
            self.port
                .update(cx, |input, cx| input.set_value(port, window, cx));
        }
        (self.test, self.error) = (None, None);
        self.show_defaults(window, cx);
    }

    fn show_defaults(&self, window: &mut Window, cx: &mut Context<Self>) {
        let id = &self.profile.params.driver;
        let defaults = Defaults::of(id);
        let port = driver::by_id(id)
            .and_then(|driver| driver.default_port())
            .map_or_else(String::new, |port| port.to_string());
        for (input, text) in [
            (&self.port, SharedString::from(port)),
            (&self.database, defaults.database.into()),
            (&self.ca_file, defaults.ca_file.into()),
            (&self.certificate_file, defaults.certificate_file.into()),
            (&self.key_file, defaults.key_file.into()),
            (&self.crl_file, defaults.crl_file.into()),
        ] {
            input.update(cx, |input, cx| input.set_placeholder(text, window, cx));
        }
        cx.notify();
    }

    /// The driver's option for an unsafe login, if it has one.
    fn trust_option(&self) -> Option<&'static str> {
        driver::by_id(&self.profile.params.driver)?.trust_option()
    }

    fn is_file(&self) -> bool {
        driver::by_id(&self.profile.params.driver).is_some_and(|driver| driver.is_file())
    }

    /// The mode of encryption, if it leaves the way to the server open to
    /// others. See [`exposed`].
    fn exposed(&self, cx: &App) -> Option<TlsMode> {
        if self.is_file() {
            return None;
        }
        exposed(
            &self.host.read(cx).value(),
            self.tls_mode.value(cx).unwrap_or_default(),
            text(&self.ca_file, cx).is_some(),
            self.use_ssh,
        )
    }

    /// What the hint about encryption offers.
    fn verify_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tls_mode.select(TlsMode::VerifyFull, window, cx);
        cx.notify();
    }

    fn pages(&self) -> &'static [(Page, &'static str)] {
        match self.is_file() {
            true => &FILE_PAGES,
            false => &PAGES,
        }
    }

    fn attach(&mut self, name: &str, file: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut input = |placeholder: &'static str, value: &str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value.to_owned())
            })
        };
        let attached = Attached {
            id: self.attached.last().map_or(0, |last| last.id + 1),
            name: input("Name", name),
            file: input("The whole path", file),
        };
        self.attached.push(attached);
        cx.notify();
    }

    /// Asks where a new database should be, and creates it there.
    fn create_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(driver) = driver::by_id(&self.profile.params.driver) else {
            return;
        };
        let folder = std::env::home_dir().unwrap_or_default();
        let path = cx.prompt_for_new_path(&folder, Some("database.db"));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let path = path.to_string_lossy().into_owned();
            let created = path.clone();
            let work = cx.background_spawn(async move { driver.create_file(&created) });
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        this.in_memory = false;
                        this.file
                            .update(cx, |input, cx| input.set_value(path, window, cx));
                        this.error = None;
                    }
                    Err(error) => this.error = Some(error.message.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn fill_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let params = self.profile.params.clone();
        let option = |name: &str| params.options.get(name).cloned();
        self.in_memory = params.file == ConnectionParams::IN_MEMORY;
        let mut set = |input: &Entity<InputState>, value: String| {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        };
        let file = match self.in_memory {
            true => String::new(),
            false => params.file.clone(),
        };
        set(&self.file, file);
        set(
            &self.busy_timeout,
            option(file_options::BUSY_TIMEOUT).unwrap_or_default(),
        );
        self.checks_keys = option(file_options::FOREIGN_KEYS).as_deref() != Some("off");
        self.never_changes = option(file_options::IMMUTABLE).as_deref() == Some("true");
        self.attached.clear();
        for (key, file) in &params.options {
            if let Some(name) = key.strip_prefix(file_options::ATTACH) {
                self.attach(name, file, window, cx);
            }
        }
    }

    fn read_file(&self, cx: &App) -> Result<ConnectionParams, Problem> {
        let path = |page, input: &Entity<InputState>, missing| {
            let path = text(input, cx).ok_or(Problem(page, missing))?;
            let is_whole = path.starts_with("~/") || std::path::Path::new(&path).is_absolute();
            let whole = "Enter the whole path of the file.";
            let home = || std::env::home_dir().map(|home| home.to_string_lossy().into_owned());
            match path.strip_prefix('~').filter(|_| is_whole) {
                Some(rest) => Ok(home().ok_or(Problem(page, whole))? + rest),
                None if is_whole => Ok(path),
                None => Err(Problem(page, whole)),
            }
        };
        let mut options = Options::new();
        if let Some(seconds) = text(&self.busy_timeout, cx) {
            let seconds: u32 = seconds
                .parse()
                .map_err(|_| Problem(Page::Options, "Times must be whole seconds."))?;
            options.insert(file_options::BUSY_TIMEOUT.into(), seconds.to_string());
        }
        if !self.checks_keys {
            options.insert(file_options::FOREIGN_KEYS.into(), "off".into());
        }
        if self.never_changes && !self.in_memory {
            options.insert(file_options::IMMUTABLE.into(), "true".into());
        }
        for attached in &self.attached {
            let file = path(
                Page::Attached,
                &attached.file,
                "Choose the file of the attached database, or remove it.",
            )?;
            let name = text(&attached.name, cx).ok_or(Problem(
                Page::Attached,
                "Enter a name for the attached database.",
            ))?;
            let is_taken = ["main", "temp"]
                .iter()
                .any(|own| name.eq_ignore_ascii_case(own))
                || options.keys().any(|key| {
                    let other = key.strip_prefix(file_options::ATTACH);
                    other.is_some_and(|other| other.eq_ignore_ascii_case(&name))
                });
            if is_taken {
                return Err(Problem(
                    Page::Attached,
                    "Each attached database needs a name of its own, and not main or temp.",
                ));
            }
            options.insert(format!("{}{name}", file_options::ATTACH), file);
        }
        Ok(ConnectionParams {
            driver: self.profile.params.driver.clone(),
            file: match self.in_memory {
                true => ConnectionParams::IN_MEMORY.into(),
                false => path(
                    Page::General,
                    &self.file,
                    "Choose a file, or create a new one.",
                )?,
            },
            read_only: self.read_only,
            options,
            ..ConnectionParams::default()
        })
    }

    /// Whether the driver has more options than there are fields for.
    fn has_options(&self) -> bool {
        self.profile.params.driver == "postgres"
    }

    /// Shows what `self.profile` says.
    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        let params = &profile.params;
        let mut set = |input: &Entity<InputState>, value: String| {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        };
        let number = |number: Option<u32>| number.map_or_else(String::new, |n| n.to_string());
        let text = |text: &Option<String>| text.clone().unwrap_or_default();
        set(&self.name, profile.name.clone());
        let (hosts, ports) = hosts_text(params);
        set(&self.host, hosts);
        set(&self.port, ports);
        set(&self.database, params.database.clone());
        set(&self.user, params.user.clone());
        set(&self.ca_file, text(&params.tls.ca_file));
        set(&self.certificate_file, text(&params.tls.certificate_file));
        set(&self.key_file, text(&params.tls.key_file));
        set(&self.crl_file, text(&params.tls.crl_file));
        let ssh = params.ssh.clone().unwrap_or_default();
        set(&self.ssh_host, ssh.host.clone());
        set(&self.ssh_port, number(ssh.port.map(u32::from)));
        set(&self.ssh_user, text(&ssh.user));
        set(&self.ssh_key_file, text(&ssh.key_file));
        set(&self.jump_hosts, ssh.jump_hosts.join(", "));
        set(&self.connect_timeout, number(params.connect_timeout));
        set(&self.keepalive, number(params.keepalive));
        set(&self.options, options_text(params));
        if let Some(driver) = driver::by_id(&params.driver) {
            self.driver.select(driver.id(), window, cx);
        }
        self.trusts_server = self.trust_option().is_some_and(|name| {
            params
                .options
                .get(name)
                .is_some_and(|value| value == "true")
        });
        self.fill_file(window, cx);
        self.show_defaults(window, cx);
        self.remember.select(profile.remember, window, cx);
        self.environment.select(profile.environment, window, cx);
        self.folder.select(profile.folder, window, cx);
        self.tls_mode.select(params.tls.mode, window, cx);
        self.color = profile.color;
        self.read_only = params.read_only;
        self.use_ssh = params.ssh.is_some();
        (self.test, self.error) = (None, None);
        cx.notify();
    }

    /// Fills the fields as soon as what was pasted makes sense.
    fn read_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value();
        self.error = None;
        cx.notify();
        if url.trim().is_empty() {
            return;
        }
        let (params, credentials) = match parse_url(&url) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.error = Some(error.message.into());
                return;
            }
        };
        // What a URL can't say stays.
        let mut profile = self.read_look(cx);
        let ssh = self.read_ssh(cx).ok().flatten();
        self.page = Page::General;
        profile.params = match params.is_file() {
            true => params,
            false => ConnectionParams { ssh, ..params },
        };
        self.profile = profile;
        self.fill(window, cx);
        let secrets = [
            (&self.password, credentials.password),
            (&self.key_passphrase, credentials.key_passphrase),
        ];
        for (input, secret) in secrets {
            if let Some(secret) = secret {
                let secret = secret.reveal().to_owned();
                input.update(cx, |input, cx| input.set_value(secret, window, cx));
            }
        }
    }

    /// Everything that isn't about reaching the server.
    fn read_look(&self, cx: &App) -> ConnectionProfile {
        ConnectionProfile {
            name: self.name.read(cx).value().trim().to_owned(),
            folder: self.folder.value(cx).flatten(),
            color: self.color,
            environment: self.environment.value(cx).unwrap_or_default(),
            remember: self.remember.value(cx).unwrap_or_default(),
            ..self.profile.clone()
        }
    }

    fn read_ssh(&self, cx: &App) -> Result<Option<SshSettings>, Problem> {
        if !self.use_ssh {
            return Ok(None);
        }
        let host = text(&self.ssh_host, cx).ok_or(Problem(
            Page::Ssh,
            "Enter the SSH server, or turn the tunnel off.",
        ))?;
        let port = text(&self.ssh_port, cx).map(|port| port.parse());
        let port = port.transpose().ok().filter(|port| *port != Some(0));
        let hops = self.jump_hosts.read(cx).value();
        let hops = hops.split(',').map(str::trim).filter(|hop| !hop.is_empty());
        Ok(Some(SshSettings {
            host,
            port: port.ok_or(Problem(
                Page::Ssh,
                "The SSH port must be a number up to 65535.",
            ))?,
            user: text(&self.ssh_user, cx),
            key_file: text(&self.ssh_key_file, cx),
            jump_hosts: hops.map(str::to_owned).collect(),
            ..self.profile.params.ssh.clone().unwrap_or_default()
        }))
    }

    fn read(&self, cx: &App) -> Result<(ConnectionProfile, Credentials), Problem> {
        let mut profile = self.read_look(cx);
        let seconds = |input: &Entity<InputState>| match text(input, cx) {
            None => Ok(None),
            Some(text) => text
                .parse()
                .map(Some)
                .map_err(|_| Problem(Page::Options, "Times must be whole seconds.")),
        };
        let Some(driver) = driver::by_id(&self.profile.params.driver) else {
            return Err(Problem(
                Page::General,
                "This version of Otterbase has no driver for this connection.",
            ));
        };
        if driver.is_file() {
            profile.params = self.read_file(cx)?;
            if profile.name.is_empty() {
                profile.name = profile.params.label();
            }
            return Ok((profile, Credentials::default()));
        }
        let hosts = read_hosts(
            &self.host.read(cx).value(),
            &self.port.read(cx).value(),
            driver.default_port().unwrap_or_default(),
        )
        .map_err(|message| Problem(Page::General, message))?;
        let mut options = match self.has_options() {
            true => read_options(&self.options.read(cx).value())
                .map_err(|message| Problem(Page::Options, message))?,
            false => self.profile.params.options.clone(),
        };
        if let Some(name) = driver.trust_option() {
            options.remove(name);
            if self.trusts_server {
                options.insert(name.into(), "true".into());
            }
        }
        let mut hosts = hosts.into_iter();
        let first = hosts.next().unwrap_or_default();
        let old = &self.profile.params;
        profile.params = ConnectionParams {
            driver: old.driver.clone(),
            host: first.host,
            port: first.port,
            fallback_hosts: hosts.collect(),
            user: text(&self.user, cx).unwrap_or_default(),
            database: text(&self.database, cx).unwrap_or_default(),
            file: String::new(),
            tls: TlsSettings {
                mode: self.tls_mode.value(cx).unwrap_or_default(),
                ca_file: text(&self.ca_file, cx),
                crl_file: text(&self.crl_file, cx),
                certificate_file: text(&self.certificate_file, cx),
                key_file: text(&self.key_file, cx),
            },
            ssh: self.read_ssh(cx)?,
            read_only: self.read_only,
            connect_timeout: seconds(&self.connect_timeout)?,
            keepalive: seconds(&self.keepalive)?,
            options,
        };
        if profile.name.is_empty() {
            profile.name = profile.params.label();
        }
        // Spaces at the ends can belong to a password.
        let secret = |input: &Entity<InputState>| {
            let value = input.read(cx).value();
            (!value.is_empty()).then(|| Password::new(value.to_string()))
        };
        let credentials = Credentials {
            password: secret(&self.password),
            key_passphrase: secret(&self.key_passphrase),
            ..Credentials::default()
        };
        Ok((profile, credentials))
    }

    /// Whether a password that was saved can't be used with what the fields
    /// say now.
    fn leads_elsewhere(&self, cx: &App) -> bool {
        let connections = State::global(cx).connections.read(cx);
        let saved = connections.profile(self.profile.id);
        saved.is_some_and(|saved| {
            let read = self.read(cx);
            read.is_ok_and(|(new, _)| {
                new.params.password_target() != saved.params.password_target()
            })
        })
    }

    /// Like [`Self::read`], but shows the user what is wrong.
    fn check(&mut self, cx: &mut Context<Self>) -> Option<(ConnectionProfile, Credentials)> {
        self.error = None;
        cx.notify();
        match self.read(cx) {
            Ok(read) => Some(read),
            Err(Problem(page, message)) => {
                self.page = page;
                self.error = Some(message.into());
                None
            }
        }
    }

    /// Saves, and connects if wanted. Whether the dialog can close.
    fn submit(&mut self, connect: bool, cx: &mut Context<Self>) -> bool {
        let Some((profile, credentials)) = self.check(cx) else {
            return false;
        };
        let id = profile.id;
        let connections = State::global(cx).connections.clone();
        connections.update(cx, |connections, cx| {
            // New settings only count for a new connection.
            let differs = connections.profile(id).map(|old| &old.params) != Some(&profile.params);
            connections.save_with(profile, credentials.clone(), cx);
            connections.set_active(id, cx);
            if connect {
                if differs {
                    connections.close(id, cx);
                }
                connections.open_with(id, credentials, cx);
            }
        });
        true
    }

    fn test(&mut self, cx: &mut Context<Self>) {
        let Some((profile, credentials)) = self.check(cx) else {
            return;
        };
        let connections = State::global(cx).connections.clone();
        let tested = connections.update(cx, |connections, cx| {
            connections.test(profile, credentials, cx)
        });
        let work = cx.spawn(async move |this, cx| {
            let result = tested.await;
            let _ = this.update(cx, |this, cx| {
                this.test = Some(match result {
                    Ok(connection) => {
                        let server = connection.server();
                        let product = connection.driver().name();
                        Test::Passed(
                            format!(
                                "Connected to {product} {}. {}",
                                server.version,
                                encryption_text(&connection)
                            )
                            .trim()
                            .to_owned()
                            .into(),
                        )
                    }
                    Err(error) => Test::Failed(error.message.into()),
                });
                cx.notify();
            });
        });
        self.test = Some(Test::Running(work));
        cx.notify();
    }
}

/// A field that can't be used, and the page it is on.
#[derive(Debug)]
struct Problem(Page, &'static str);

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut pages = PAGES.iter().chain(&FILE_PAGES);
        let page = pages.find(|(page, _)| page == self);
        f.write_str(page.map_or("", |(_, name)| name))
    }
}

/// The mode, if somebody between this machine and the server could read along
/// or pose as the server: a host that is surely on another network, nobody
/// checks who answers, and no SSH tunnel carries the connection. A tunnel is
/// encrypted and checks its own server, and whatever lies behind it is that
/// server's own network, which nobody can judge from here. With a CA file,
/// “Required” checks the authority.
fn exposed(hosts: &str, mode: TlsMode, has_authority: bool, tunnelled: bool) -> Option<TlsMode> {
    let checked = match mode {
        TlsMode::Disable | TlsMode::Prefer => false,
        TlsMode::Require => has_authority,
        TlsMode::VerifyCa | TlsMode::VerifyFull => true,
    };
    (!checked && !tunnelled && is_remote_host(hosts)).then_some(mode)
}

/// Without spaces at the ends. `None` if nothing is left.
fn text(input: &Entity<InputState>, cx: &App) -> Option<String> {
    let value = input.read(cx).value();
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Several hosts are written with commas, as in a URL.
fn hosts_text(params: &ConnectionParams) -> (String, String) {
    let hosts: Vec<_> = params.hosts().map(|(host, _)| host.to_owned()).collect();
    let mut ports: Vec<_> = params.hosts().map(|(_, port)| port.to_string()).collect();
    if ports.iter().all(|port| *port == ports[0]) {
        ports.truncate(1);
    }
    (hosts.join(","), ports.join(","))
}

fn read_hosts(hosts: &str, ports: &str, default: u16) -> Result<Vec<HostPort>, &'static str> {
    let ports: Vec<_> = ports.split(',').map(str::trim).collect();
    let hosts: Vec<_> = hosts.split(',').map(str::trim).collect();
    if ports.len() > 1 && ports.len() != hosts.len() {
        return Err("Enter one port, or as many as there are hosts.");
    }
    let host = |(ix, host): (usize, &&str)| {
        let port = ports.get(ix).or(ports.first()).copied().unwrap_or("");
        Ok(HostPort {
            host: match *host {
                "" => "localhost".to_owned(),
                host => host.to_owned(),
            },
            port: match port {
                "" => default,
                port => port
                    .parse()
                    .ok()
                    .filter(|port| *port > 0)
                    .ok_or("The port must be a number up to 65535.")?,
            },
        })
    };
    hosts.iter().enumerate().map(host).collect()
}

type Options = std::collections::BTreeMap<String, String>;

/// `key=value`, separated by spaces.
fn options_text(params: &ConnectionParams) -> String {
    let quote = |value: &String| match value.contains([' ', '\'', '\\']) || value.is_empty() {
        true => format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'")),
        false => value.clone(),
    };
    let pairs = params.options.iter();
    let pairs: Vec<_> = pairs
        .map(|(key, value)| format!("{key}={}", quote(value)))
        .collect();
    pairs.join(" ")
}

fn read_options(text: &str) -> Result<Options, &'static str> {
    if text.trim().is_empty() {
        return Ok(Options::new());
    }
    let read = |text: &str| parse_url(&format!("host=localhost {text}")).ok();
    let unknown = "One of the other parameters isn't known. Write them as name=value.";
    let (params, credentials) = read(text).ok_or(unknown)?;
    let (plain, _) = read("").ok_or(unknown)?;
    let options = params.options.clone();
    // Whatever has a field of its own would be lost without a word.
    let expected = ConnectionParams {
        options: options.clone(),
        ..plain
    };
    match params == expected && credentials == Credentials::default() {
        true => Ok(options),
        false => Err("One of the other parameters has a field of its own. Use that instead."),
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Entity, TestAppContext, prelude::*};
    use otterbase_store::Store;

    use super::{
        ConnectionForm, ConnectionParams, ConnectionProfile, HostPort, Purpose, TlsMode, exposed,
        hosts_text, options_text, parse_url, read_hosts, read_options,
    };
    use crate::tests::TestApp;

    fn form(app: &mut TestApp, url: &str) -> Entity<ConnectionForm> {
        let profile = ConnectionProfile::new(parse_url(url).unwrap().0);
        app.update(|window, cx| cx.new(|cx| ConnectionForm::new(Purpose::Add, profile, window, cx)))
    }

    #[gpui_kit::test]
    fn fields_follow_the_kind_of_server(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let form = form(&mut app, "postgres://me@h/d?application_name=a");
        let read = |app: &mut TestApp| {
            app.update(|_, cx| form.read(cx).read(cx).map(|(profile, _)| profile.params))
                .unwrap()
        };
        assert_eq!(read(&mut app).options["application_name"], "a");
        let pick = |app: &mut TestApp, id| {
            app.update(|window, cx| {
                form.update(cx, |form, cx| form.driver.select(id, window, cx));
                // As a click does.
                let choice = form.read(cx).driver.state().clone();
                choice.update(cx, |_, cx| cx.notify());
            });
        };
        pick(&mut app, "mysql");
        let params = read(&mut app);
        assert_eq!((params.driver.as_str(), params.port), ("mysql", 3306));
        assert_eq!(params.label(), "me@h/d");
        // They mean nothing to another server.
        assert!(params.options.is_empty());
        // A port that was chosen stays.
        app.update(|window, cx| {
            let port = form.read(cx).port.clone();
            port.update(cx, |port, cx| port.set_value("7", window, cx));
        });
        pick(&mut app, "postgres");
        let params = read(&mut app);
        assert_eq!((params.driver.as_str(), params.port), ("postgres", 7));
    }

    #[gpui_kit::test]
    fn a_pasted_mysql_url_fills_the_fields(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let form = form(&mut app, "postgres://me@h/d");
        let paste = |app: &mut TestApp, text: &'static str| {
            app.update(|window, cx| {
                let url = form.read(cx).url.clone();
                url.update(cx, |url, cx| url.set_value(text, window, cx));
                form.update(cx, |form, cx| form.read_url(window, cx));
            });
            app.update(|_, cx| form.read(cx).read(cx)).unwrap()
        };
        let (profile, credentials) = paste(
            &mut app,
            "jdbc:mysql://db:1/shop?user=a&password=x&sslMode=DISABLED&allowPublicKeyRetrieval=true",
        );
        let params = profile.params;
        assert_eq!((params.driver.as_str(), params.port), ("mysql", 1));
        assert_eq!(params.label(), "a@db:1/shop");
        assert_eq!(params.tls.mode, TlsMode::Disable);
        assert_eq!(credentials.password.unwrap().reveal(), "x");
        let option = app.update(|_, cx| form.read(cx).trust_option()).unwrap();
        assert_eq!(params.options[option], "true");
        app.update(|_, cx| form.update(cx, |form, _| form.trusts_server = false));
        let (profile, _) = app.update(|_, cx| form.read(cx).read(cx)).unwrap();
        assert!(profile.params.options.is_empty());
        let (profile, _) = paste(&mut app, "postgres://b@h/d");
        assert_eq!(profile.params.driver, "postgres");
    }

    #[gpui_kit::test]
    fn a_file_has_fields_of_its_own(cx: &mut TestAppContext) {
        let mut app = TestApp::start(Store::in_memory(), cx);
        let form = form(&mut app, "postgres://me@h/d");
        let paste = |app: &mut TestApp, text: &str| {
            let text = text.to_owned();
            app.update(|window, cx| {
                let url = form.read(cx).url.clone();
                url.update(cx, |url, cx| url.set_value(text, window, cx));
                form.update(cx, |form, cx| form.read_url(window, cx));
            });
        };
        let read = |app: &mut TestApp| app.update(|_, cx| form.read(cx).read(cx));
        let url = "sqlite:///a/b%20c.db?mode=ro&foreign_keys=off&busy_timeout=9000\
                   &attach=old%3D/x/y.db";
        paste(&mut app, url);
        let (profile, _) = read(&mut app).unwrap();
        assert_eq!(profile.params, parse_url(url).unwrap().0);
        app.update(|window, cx| {
            let file = if cfg!(windows) { "C:/z.db" } else { "/z.db" };
            form.update(cx, |form, cx| form.attach("OLD", file, window, cx));
        });
        assert!(read(&mut app).unwrap_err().1.contains("a name of its own"));
        paste(&mut app, ":memory:");
        assert_eq!(read(&mut app).unwrap().0.params.file, ":memory:");
        app.update(|_, cx| form.update(cx, |form, _| form.in_memory = false));
        assert!(read(&mut app).unwrap_err().1.starts_with("Choose a file"));
        paste(&mut app, "mysql://a@b/c");
        let (profile, _) = read(&mut app).unwrap();
        assert!(!profile.params.is_file());
    }

    #[test]
    fn only_an_open_way_to_a_far_host_is_exposed() {
        use TlsMode::{Disable, Prefer, Require, VerifyCa, VerifyFull};
        let far = "db.example.com";
        for mode in [Disable, Prefer, Require] {
            assert_eq!(exposed(far, mode, false, false), Some(mode));
            assert_eq!(exposed(far, mode, false, true), None);
            assert_eq!(exposed("localhost", mode, false, false), None);
            assert_eq!(exposed("", mode, false, false), None);
            assert_eq!(exposed("/var/run/postgresql", mode, false, false), None);
            assert_eq!(exposed("10.0.0.5", mode, false, false), None);
            assert_eq!(exposed("localhost,8.8.8.8", mode, false, false), Some(mode));
        }
        for mode in [VerifyCa, VerifyFull] {
            assert_eq!(exposed(far, mode, false, false), None);
        }
        // An authority is checked wherever there is one, but "If possible"
        // can still end up without encryption.
        assert_eq!(exposed(far, Require, true, false), None);
        assert_eq!(exposed(far, Prefer, true, false), Some(Prefer));
        assert_eq!(exposed(far, Disable, true, false), Some(Disable));
    }

    #[test]
    fn hosts_there_and_back() {
        for (url, hosts, ports) in [
            ("postgres://h/d", "h", "5432"),
            ("postgres://a:1,b:2/d", "a,b", "1,2"),
            ("postgres://a:1,b:1/d", "a,b", "1"),
        ] {
            let params = parse_url(url).unwrap().0;
            assert_eq!(hosts_text(&params), (hosts.into(), ports.into()));
            let read = read_hosts(hosts, ports, 5432).unwrap();
            let expected = params.hosts().map(|(host, port)| HostPort {
                host: host.into(),
                port,
            });
            assert_eq!(read, expected.collect::<Vec<_>>());
        }
        assert_eq!(read_hosts("", "", 1).unwrap()[0].port, 1);
        for (hosts, ports) in [("a", "x"), ("a", "0"), ("a", "70000"), ("a", "1,2")] {
            assert!(read_hosts(hosts, ports, 5432).is_err(), "{ports}");
        }
    }

    #[test]
    fn options_there_and_back() {
        let text = r"application_name='it\'s \\ me' options='-c a=b'";
        let options = read_options(text).unwrap();
        assert_eq!(options["application_name"], r"it's \ me");
        let params = ConnectionParams {
            options,
            ..ConnectionParams::default()
        };
        assert_eq!(options_text(&params), text);
        assert!(read_options(" ").unwrap().is_empty());
        for bad in ["sslmode=require", "password=x", "x=1", "application_name"] {
            assert!(read_options(bad).is_err(), "{bad}");
        }
    }
}
