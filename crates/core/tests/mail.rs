//! Mail against the servers of `scripts/test-mail up`, which never pass it on.

use std::{
    io::{Read as _, Write as _},
    net::TcpStream,
    path::PathBuf,
    process::Command,
};

use otterbase_core::{
    Password,
    mail::{Mail, MailSecurity, MailServer, send},
};
use serde_json::Value;

/// Set for a test that runs itself again, trusting the CA of the servers.
const CHILD: &str = "OTTERBASE_TEST_CHILD";
const TLS: u16 = 55565;
const STARTTLS: u16 = 55587;
const OPEN: u16 = 55525;

/// Whether to go on. The CA is only trusted in a process of its own.
fn trusted(test: &str) -> bool {
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let Some(folder) = std::env::var_os("OTTERBASE_TEST_MAIL").map(PathBuf::from) else {
        eprintln!("SKIPPED: OTTERBASE_TEST_MAIL is not set");
        return false;
    };
    let status = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env(CHILD, "yes")
        .env("SSL_CERT_FILE", folder.join("ca.crt"))
        .env_remove("SSL_CERT_DIR")
        .status();
    assert!(status.unwrap().success());
    false
}

fn server(port: u16, security: MailSecurity) -> MailServer {
    MailServer {
        host: "localhost".into(),
        port,
        security,
        user: match security {
            MailSecurity::None => String::new(),
            _ => "otter".into(),
        },
        from: "Otterbase <otter@example.com>".into(),
    }
}

fn mail(subject: &str) -> Mail {
    Mail {
        to: vec!["a@example.com".into(), "b@example.com".into()],
        subject: subject.into(),
        text: "Backed up, 1.2 MB.\nÄtsch.".into(),
        files: Vec::new(),
    }
}

/// What the server behind this port has with a subject.
fn arrived(port: u16, subject: &str) -> Vec<Value> {
    let get = |path: &str| -> Value {
        let mut stream = TcpStream::connect(("127.0.0.1", port + 1000)).unwrap();
        write!(stream, "GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
    };
    let all = get("/api/v1/messages?limit=500");
    let mut found = Vec::new();
    for message in all["messages"].as_array().unwrap() {
        if message["Subject"] == subject {
            let id = message["ID"].as_str().unwrap();
            found.push(get(&format!("/api/v1/message/{id}")));
        }
    }
    found
}

fn unique(name: &str) -> String {
    format!("{name} {}", uuid::Uuid::new_v4())
}

#[test]
fn arrives_with_its_files() {
    if !trusted("arrives_with_its_files") {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("orders.csv");
    std::fs::write(&path, "id\n1\n").unwrap();
    let secret = Password::new("secret");
    for (port, security) in [
        (TLS, MailSecurity::Tls),
        (STARTTLS, MailSecurity::StartTls),
        (OPEN, MailSecurity::None),
    ] {
        let mut mail = mail(&unique("Nightly"));
        mail.files.push(path.clone());
        send(&server(port, security), Some(&secret), &mail).unwrap();
        let found = arrived(port, &mail.subject);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["To"].as_array().unwrap().len(), 2);
        assert!(found[0]["Text"].as_str().unwrap().contains("Ätsch"));
        assert_eq!(found[0]["Attachments"][0]["FileName"], "orders.csv");
        assert_eq!(found[0]["Attachments"][0]["Size"], 5);
    }
}

#[test]
fn a_wrong_password_is_refused() {
    if !trusted("a_wrong_password_is_refused") {
        return;
    }
    let wrong = Password::new("hunter2");
    let server = server(TLS, MailSecurity::Tls);
    let error = send(&server, Some(&wrong), &mail("x")).unwrap_err();
    assert!(
        error.contains("refused") && !error.contains("hunter2"),
        "{error}"
    );
    let error = send(&server, None, &mail("x")).unwrap_err();
    assert!(error.contains("password"), "{error}");
}

/// The password must not leave before the connection is safe.
#[test]
fn nothing_is_sent_without_the_encryption_that_was_asked_for() {
    if std::env::var_os("OTTERBASE_TEST_MAIL").is_none() {
        eprintln!("SKIPPED: OTTERBASE_TEST_MAIL is not set");
        return;
    }
    let secret = Password::new("secret");
    let subject = unique("Never");
    for (port, security) in [
        // Here nobody trusts the CA.
        (TLS, MailSecurity::Tls),
        (STARTTLS, MailSecurity::StartTls),
        // These don't speak what is wanted.
        (OPEN, MailSecurity::Tls),
        (OPEN, MailSecurity::StartTls),
        (STARTTLS, MailSecurity::Tls),
    ] {
        let error = send(&server(port, security), Some(&secret), &mail(&subject)).unwrap_err();
        assert!(!error.contains("InvalidContentType"), "{error}");
        assert!(arrived(port, &subject).is_empty());
    }
    let nobody = server(1, MailSecurity::Tls);
    let error = send(&nobody, Some(&secret), &mail(&subject)).unwrap_err();
    assert!(error.contains("Nothing answers"), "{error}");
}
