//! The command line program of a database, going the way of its connection.

mod common;

use std::{path::PathBuf, process::Command};

use common::{open, open_with, test_conn};
use otterbase_core::{
    Connection, ConnectionProfile, Core, Credentials, Password, Question, SshSettings, client::*,
    parse_url, transport::askpass,
};

fn prepare(connection: &Connection) -> Option<Client> {
    let client = connection
        .client(None, false)
        .unwrap()
        .recv_blocking()
        .unwrap();
    match client {
        Err(ClientError::Missing { message, .. }) => {
            eprintln!("SKIPPED: {message}");
            None
        }
        client => Some(client.unwrap()),
    }
}

/// Runs the statement and returns what the program wrote, errors last.
fn ask(client: &Client, sql: &str) -> String {
    let mut command = Command::new(&client.program);
    for name in &client.without {
        command.env_remove(name);
    }
    command
        .args(&client.arguments)
        .args(["--no-psqlrc", "-tAc", sql])
        .envs(client.environment.iter().map(|(name, value)| (name, value)));
    let output = command.output().unwrap();
    let mut text = String::from_utf8(output.stdout).unwrap();
    text.push_str(&String::from_utf8(output.stderr).unwrap());
    text.trim().to_owned()
}

#[test]
fn connects_like_the_connection() {
    let Some((_core, connection)) = open(|_| ()) else {
        return;
    };
    let Some(client) = prepare(&connection) else {
        return;
    };
    let params = &connection.profile().params;
    let who = format!("{}|{}", params.user, params.database);
    assert_eq!(ask(&client, "select current_user, current_database()"), who);
    assert_eq!(ask(&client, "show application_name"), "psql");
    assert_eq!(ask(&client, "show transaction_read_only"), "off");
}

/// The connection may have been opened before it was made read-only.
#[test]
fn a_program_can_be_read_only_by_itself() {
    let Some((_core, connection)) = open(|_| ()) else {
        return;
    };
    let client = connection.client(None, true).unwrap().recv_blocking();
    let client = match client.unwrap() {
        Err(ClientError::Missing { message, .. }) => return eprintln!("SKIPPED: {message}"),
        client => client.unwrap(),
    };
    assert_eq!(ask(&client, "show transaction_read_only"), "on");
}

#[test]
fn a_read_only_connection_stays_one() {
    let Some((_core, connection)) = open(|profile| profile.params.read_only = true) else {
        return;
    };
    let Some(client) = prepare(&connection) else {
        return;
    };
    let answer = ask(&client, "create table never_made (a int)");
    assert!(answer.contains("read-only transaction"), "{answer}");
}

#[test]
fn says_what_is_missing() {
    let Some((_core, connection)) = open(|_| ()) else {
        return;
    };
    let empty = tempfile::tempdir().unwrap();
    let client = connection
        .client(Some(empty.path().to_owned()), false)
        .unwrap();
    let error = client.recv_blocking().unwrap().unwrap_err();
    assert!(matches!(&error, ClientError::Missing { .. }), "{error}");
    assert!(error.to_string().starts_with("psql wasn't found in "));
}

#[test]
fn goes_through_encryption_with_a_password() {
    let Some(folder) = test_conn() else { return };
    let core = Core::new().unwrap();
    let url = format!(
        "postgres://scram_user:otter@localhost:55441/postgres?sslmode=verify-full&sslrootcert={}",
        folder.join("ca.crt").display()
    );
    let (params, credentials) = parse_url(&url).unwrap();
    let opened = core.open(&ConnectionProfile::new(params), credentials);
    let connection = opened.recv_blocking().unwrap().unwrap();
    let Some(client) = prepare(&connection) else {
        return;
    };
    let encrypted = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";
    assert_eq!(ask(&client, encrypted), "t");
    // Neither the arguments nor the environment give the password away.
    let shown = format!("{:?}{:?}", client.arguments, client.environment);
    assert!(!shown.contains("otter\""), "{shown}");
    // The way closes with it.
    let folder = client.environment.iter().find(|(name, _)| name == "PGHOST");
    let folder = PathBuf::from(&folder.unwrap().1);
    assert!(folder.exists());
    drop(client);
    assert!(!folder.exists());
}

#[test]
fn goes_through_a_tunnel() {
    if std::env::var_os("OTTERBASE_TEST_WINE").is_some() {
        return eprintln!("SKIPPED: Wine has no ssh");
    }
    let Some(folder) = test_conn() else { return };
    askpass::set_helper(PathBuf::from(env!("CARGO_BIN_EXE_otterbase-askpass")));
    let core = Core::new().unwrap();
    let config = tempfile::tempdir().unwrap();
    let path = config.path().join("config");
    let text = format!(
        "Host front\n HostName 127.0.0.1\n Port 55422\n User otter\n IdentityFile {}\n \
         IdentitiesOnly yes\n IdentityAgent none\n UserKnownHostsFile {}\n \
         GlobalKnownHostsFile /dev/null\n",
        folder.join("id").display(),
        config.path().join("known").display()
    );
    std::fs::write(&path, text).unwrap();
    let (mut params, _) = parse_url("postgres://postgres@localhost:5432/postgres").unwrap();
    params.ssh = Some(SshSettings {
        host: "front".into(),
        config_file: Some(path.display().to_string()),
        ..SshSettings::default()
    });
    let profile = ConnectionProfile::new(params);
    let connection = open_with(
        &core,
        &profile,
        Credentials::default(),
        |prompt| match prompt.question {
            Question::HostKey { .. } => prompt.accept(),
            _ => prompt.answer(Password::new("otter")),
        },
    );
    let connection = connection.unwrap();
    let Some(client) = prepare(&connection) else {
        return;
    };
    assert_eq!(ask(&client, "select 1 + 1"), "2");
}
