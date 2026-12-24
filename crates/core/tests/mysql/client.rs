//! `mysql` and `mariadb` in the terminal, each with each server. They are
//! skipped without those of `scripts/test-mysql-tools`.

use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use otterbase_core::{
    Connection,
    client::{Client, ClientError},
};

use crate::{
    backup::programs,
    server::{Server, cell, each},
};

pub fn prepare(connection: &Connection, folder: &Path, read_only: bool) -> Client {
    let client = connection.client(Some(folder.to_owned()), read_only);
    client.unwrap().recv_blocking().unwrap().unwrap()
}

/// The program, with nothing of the user's around it.
fn command(client: &Client, home: &Path) -> Command {
    let mut command = Command::new(&client.program);
    for name in &client.without {
        command.env_remove(name);
    }
    command
        .args(&client.arguments)
        .envs(client.environment.iter().map(|(name, value)| (name, value)))
        .env("HOME", home)
        .env("MYSQL_HISTFILE", "/dev/null")
        .env("MARIADB_HISTFILE", "/dev/null");
    command
}

/// Runs the statement and returns what the program wrote, errors last.
pub fn ask(client: &Client, sql: &str) -> String {
    let home = tempfile::tempdir().unwrap();
    let mut command = command(client, home.path());
    let output = command.args(["-NBe", sql]).output().unwrap();
    let mut text = String::from_utf8(output.stdout).unwrap();
    text.push_str(&String::from_utf8(output.stderr).unwrap());
    text.trim().to_owned()
}

fn everywhere(name: &str, test: impl Fn(&Server, &Path)) {
    let programs = programs();
    each(name, |server| {
        for folder in &programs {
            eprintln!("with {}", folder.display());
            test(server, folder);
        }
    });
}

#[test]
fn connects_like_the_connection() {
    everywhere("client", |server, folder| {
        let connection = server.open(|_| ());
        let client = prepare(&connection, folder, false);
        let ours = "select concat_ws(' ', current_user(), database(), @@character_set_client)";
        assert_eq!(ask(&client, ours), cell(connection.metadata(), ours));
        // Not what the editor needs, but what the server is set up with.
        let same = "select @@session.sql_mode = @@global.sql_mode";
        assert_eq!(ask(&client, same), "1");
        assert_eq!(ask(&client, "select 'ä🦦'"), "ä🦦");
        assert_eq!(ask(&client, "use mysql; select database()"), "mysql");
        let wrong = ask(&client, "select * from nothing_here");
        assert!(wrong.contains("ERROR 1146 (42S02)"), "{wrong}");
    });
}

/// The options of the user stay, but never lead to another server.
#[test]
fn options_of_the_user_dont_get_in_the_way() {
    everywhere("client_options", |server, folder| {
        let connection = server.open(|_| ());
        let client = prepare(&connection, folder, false);
        let home = tempfile::tempdir().unwrap();
        let options = "[client]\nhost = 192.0.2.1\nport = 1\nsocket = /nowhere.sock\n\
                       user = nobody\npassword = wrong\nprotocol = tcp\n\
                       [mysql]\ndatabase = nowhere\nskip-column-names\n";
        std::fs::write(home.path().join(".my.cnf"), options).unwrap();
        let mut command = command(&client, home.path());
        let output = command
            .args(["-Be", "select database() x"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        // Without the name of the column, as the file wants it.
        assert_eq!(text, cell(&server.session, "select database()"), "{error}");
    });
}

#[test]
fn a_connection_without_a_database_works() {
    everywhere("client_none", |server, folder| {
        let connection = server.open(|profile| profile.params.database.clear());
        let client = prepare(&connection, folder, false);
        assert_eq!(ask(&client, "select database() is null"), "1");
    });
}

/// The connection may have been opened before it was made read-only.
#[test]
fn a_program_can_be_read_only() {
    everywhere("client_read_only", |server, folder| {
        for (is_connection, is_program) in [(true, false), (false, true)] {
            let connection = server.open(|profile| profile.params.read_only = is_connection);
            let client = prepare(&connection, folder, is_program);
            let answer = ask(&client, "create table never_made (a int)");
            assert!(answer.contains("READ ONLY transaction"), "{answer}");
        }
    });
}

/// Stopping goes over a second connection, by the number of the session.
#[test]
fn ctrl_c_stops_its_own_statement() {
    everywhere("client_stop", |server, folder| {
        let connection = server.open(|_| ());
        let client = prepare(&connection, folder, false);
        let home = tempfile::tempdir().unwrap();
        let id = ask(&client, "select connection_id() > 1");
        assert_eq!(id, "1");
        let mark = "select sleep(31.7)";
        let mut command = command(&client, home.path());
        let command = command.args(["-NBe", mark]);
        let started = Instant::now();
        let child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let runs = "select count(*) from information_schema.processlist \
                    where info = 'select sleep(31.7)' and state = 'User sleep'";
        while cell(connection.metadata(), runs) != "1" {
            assert!(started.elapsed() < Duration::from_secs(15), "never ran");
            std::thread::sleep(Duration::from_millis(50));
        }
        let kill = Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status();
        assert!(kill.unwrap().success());
        child.wait_with_output().unwrap();
        while cell(connection.metadata(), runs) != "0" {
            assert!(started.elapsed() < Duration::from_secs(20), "still runs");
            std::thread::sleep(Duration::from_millis(50));
        }
    });
}

#[test]
fn says_what_is_missing() {
    each("client_missing", |server| {
        let empty = tempfile::tempdir().unwrap();
        let connection = server.open(|_| ());
        let client = connection.client(Some(empty.path().to_owned()), false);
        let error = client.unwrap().recv_blocking().unwrap().unwrap_err();
        assert!(matches!(&error, ClientError::Missing { .. }), "{error}");
        let name = if server.is_maria { "mariadb" } else { "mysql" };
        let text = format!("{name} wasn't found in ");
        assert!(error.to_string().starts_with(&text), "{error}");
    });
}
