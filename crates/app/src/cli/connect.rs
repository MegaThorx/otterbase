//! Finds a connection and opens it, asking in the terminal if there is one.

use std::io::IsTerminal as _;

use otterbase_core::{
    Connection, ConnectionParams, ConnectionProfile, Core, Credentials, Password, Prompt, Prompts,
    Question, Remember, parse_url,
};
use otterbase_store::{Store, Vault};

use super::{
    Failure,
    args::{ConnectionArgs, FromArgs},
    tell, tell_part,
};

const PASSWORD: &str = "OTTERBASE_PASSWORD";
const URL: &str = "OTTERBASE_URL";
const FROM_PASSWORD: &str = "OTTERBASE_FROM_PASSWORD";
const FROM_URL: &str = "OTTERBASE_FROM_URL";

pub fn saved() -> Result<Vec<ConnectionProfile>, Failure> {
    let (store, opened) = Store::open(otterbase_store::data_dir());
    let failed = |error| Failure::file(format!("The saved connections can't be read: {error}"));
    opened.recv_blocking().map_err(failed)?;
    store.connections().list().recv_blocking().map_err(failed)
}

fn find(name: &str) -> Result<ConnectionProfile, Failure> {
    let mut profiles = saved()?;
    if let Some(at) = profiles.iter().position(|p| p.id.to_string() == name) {
        return Ok(profiles.swap_remove(at));
    }
    let fits = |exact: bool| {
        profiles.iter().filter(move |profile| match exact {
            true => profile.name == name,
            false => profile.name.to_lowercase() == name.to_lowercase(),
        })
    };
    let mut found: Vec<_> = fits(true).collect();
    if found.is_empty() {
        found = fits(false).collect();
    }
    match found[..] {
        [one] => Ok(one.clone()),
        [] => Err(Failure::usage(format!(
            "There is no saved connection “{name}”. “otterbase connections” lists them."
        ))),
        _ => Err(Failure::usage(format!(
            "Several connections are called “{name}”. Use the id that “otterbase connections” \
             shows."
        ))),
    }
}

pub fn choose(args: &ConnectionArgs) -> Result<(ConnectionProfile, Credentials), Failure> {
    let found = search(
        args.connection.as_deref(),
        args.url.as_deref(),
        PASSWORD,
        URL,
    )?;
    found.ok_or_else(|| {
        Failure::usage(format!(
            "Name a connection with --connection or --url, or set {URL}."
        ))
    })
}

/// The connection that is only read from, if one is named.
pub fn choose_from(args: &FromArgs) -> Result<Option<(ConnectionProfile, Credentials)>, Failure> {
    search(
        args.from.as_deref(),
        args.from_url.as_deref(),
        FROM_PASSWORD,
        FROM_URL,
    )
}

/// A saved connection by its number, for a job that was saved.
pub fn choose_id(id: uuid::Uuid) -> Result<(ConnectionProfile, Credentials), Failure> {
    let found = search(Some(&id.to_string()), None, FROM_PASSWORD, FROM_URL)?;
    found.ok_or_else(|| Failure::usage("There is no such connection."))
}

fn search(
    name: Option<&str>,
    url: Option<&str>,
    password_variable: &str,
    url_variable: &str,
) -> Result<Option<(ConnectionProfile, Credentials)>, Failure> {
    let set = std::env::var(url_variable)
        .ok()
        .filter(|url| !url.is_empty());
    let password = std::env::var(password_variable).ok();
    let (profile, mut credentials) = if let Some(name) = name {
        let profile = find(name)?;
        let known = match profile.remember {
            Remember::Keychain => {
                let vault = Vault::new(otterbase_store::keychain());
                let known = vault.credentials(profile.id, profile.remember, &profile.params);
                if let (Some(problem), None) = (&known.problem, &password) {
                    tell(problem);
                }
                known.credentials
            }
            _ => Credentials::default(),
        };
        (profile, known)
    } else if let Some(url) = url {
        let (params, credentials) = read_url(url)?;
        if credentials != Credentials::default() {
            // Everyone on this computer can read arguments.
            return Err(Failure::usage(format!(
                "A password can't be in an argument. Put it into the variable \
                 {password_variable}, or the whole URL into {url_variable}."
            )));
        }
        (ConnectionProfile::new(params), credentials)
    } else if let Some(url) = set {
        let (params, credentials) = read_url(&url)?;
        (ConnectionProfile::new(params), credentials)
    } else {
        return Ok(None);
    };
    if let Some(password) = password {
        credentials.password = Some(Password::new(password));
    }
    Ok(Some((profile, credentials)))
}

/// The settings of the connection that is named, if one is, without asking the
/// keychain for a password.
pub fn params(args: &ConnectionArgs) -> Result<Option<ConnectionParams>, Failure> {
    if let Some(name) = &args.connection {
        return find(name).map(|profile| Some(profile.params));
    }
    let set = || std::env::var(URL).ok().filter(|url| !url.is_empty());
    let Some(url) = args.url.clone().or_else(set) else {
        return Ok(None);
    };
    read_url(&url).map(|(params, _)| Some(params))
}

fn read_url(url: &str) -> Result<(ConnectionParams, Credentials), Failure> {
    parse_url(url).map_err(|error| Failure::usage(error.message))
}

pub fn open(
    core: &Core,
    profile: &ConnectionProfile,
    credentials: Credentials,
) -> Result<Connection, Failure> {
    let can_ask = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let prompts = can_ask.then(|| {
        let (prompts, asked) = Prompts::new();
        std::thread::spawn(move || {
            while let Ok(prompt) = asked.recv_blocking() {
                answer(prompt);
            }
        });
        prompts
    });
    let opened = core.open_with(profile, credentials, prompts);
    let opened = opened.recv_blocking().map_err(|_| Failure::cancelled())?;
    opened.map_err(|error| Failure::connection(error.to_string()))
}

/// Dropping the prompt declines.
fn answer(prompt: Prompt) {
    let secret = |text: String| rpassword::prompt_password(text).ok();
    match &prompt.question {
        Question::Password { user, refused } => {
            if let Some(refused) = refused {
                tell(refused);
            }
            if let Some(password) = secret(format!("Password for {user}: ")) {
                prompt.answer(Password::new(password));
            }
        }
        Question::KeyPassphrase { file, .. } => {
            if let Some(password) = secret(format!("Passphrase for {file}: ")) {
                prompt.answer(Password::new(password));
            }
        }
        Question::Ssh { text, .. } => {
            if let Some(password) = secret(format!("{text} ")) {
                prompt.answer(Password::new(password));
            }
        }
        Question::HostKey { host, key } => {
            tell(format_args!(
                "The SSH server {host} isn't known yet. Its key is {key}."
            ));
            if says_yes() {
                prompt.accept();
            }
        }
        Question::Confirm { text } => {
            tell(text);
            if says_yes() {
                prompt.accept();
            }
        }
        Question::Notice { text } => tell(text),
    }
}

fn says_yes() -> bool {
    tell_part(format_args!("Go on? Type yes: "));
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    read.is_ok() && line.trim().eq_ignore_ascii_case("yes")
}
