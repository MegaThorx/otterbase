//! Finds a connection and opens it, asking in the terminal if there is one.

use std::io::IsTerminal as _;

use otterbase_core::{
    Connection, ConnectionParams, ConnectionProfile, Core, Credentials, Password, Prompt, Prompts,
    Question, Remember, parse_url,
};
use otterbase_store::{Store, Vault};

use super::{Failure, args::ConnectionArgs};

const PASSWORD: &str = "OTTERBASE_PASSWORD";
const URL: &str = "OTTERBASE_URL";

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
    let (profile, mut credentials) = if let Some(name) = &args.connection {
        let profile = find(name)?;
        let known = match profile.remember {
            Remember::Keychain => {
                let vault = Vault::new(otterbase_store::keychain());
                let known = vault.credentials(profile.id, profile.remember, &profile.params);
                if let Some(problem) = &known.problem {
                    eprintln!("{problem}");
                }
                known.credentials
            }
            _ => Credentials::default(),
        };
        (profile, known)
    } else if let Some(url) = &args.url {
        let (params, credentials) = read_url(url)?;
        if credentials != Credentials::default() {
            // Everyone on this computer can read arguments.
            return Err(Failure::usage(format!(
                "A password can't be in an argument. Put it into the variable {PASSWORD}, or \
                 the whole URL into {URL}."
            )));
        }
        (ConnectionProfile::new(params), credentials)
    } else if let Some(url) = std::env::var(URL).ok().filter(|url| !url.is_empty()) {
        let (params, credentials) = read_url(&url)?;
        (ConnectionProfile::new(params), credentials)
    } else {
        return Err(Failure::usage(format!(
            "Name a connection with --connection or --url, or set {URL}."
        )));
    };
    if let Ok(password) = std::env::var(PASSWORD) {
        credentials.password = Some(Password::new(password));
    }
    Ok((profile, credentials))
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
                eprintln!("{refused}");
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
            eprintln!("The SSH server {host} isn't known yet. Its key is {key}.");
            if says_yes() {
                prompt.accept();
            }
        }
        Question::Confirm { text } => {
            eprintln!("{text}");
            if says_yes() {
                prompt.accept();
            }
        }
        Question::Notice { text } => eprintln!("{text}"),
    }
}

fn says_yes() -> bool {
    eprint!("Go on? Type yes: ");
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    read.is_ok() && line.trim().eq_ignore_ascii_case("yes")
}
