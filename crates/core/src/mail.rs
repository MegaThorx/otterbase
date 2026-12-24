//! Mail over SMTP. It goes only where the user said, through the server the
//! user set up.

use std::{
    fs, io,
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use lettre::{
    Address, Message, SmtpTransport, Transport as _,
    message::{Attachment, Mailbox, MultiPart, SinglePart, header::ContentType},
    transport::smtp::{
        Error as SmtpError,
        authentication::Credentials,
        client::{CertificateStore, Tls, TlsParameters},
    },
};
use serde::{Deserialize, Serialize};

use crate::Password;

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailSecurity {
    /// Encrypted from the first byte, usually on port 465.
    #[default]
    Tls,
    /// Starts in the open and must switch to TLS before anything is said,
    /// usually on port 587.
    StartTls,
    None,
}

impl MailSecurity {
    pub fn usual_port(self) -> u16 {
        match self {
            Self::Tls => 465,
            Self::StartTls => 587,
            Self::None => 25,
        }
    }
}

/// Where mail is handed in. Without the password.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailServer {
    pub host: String,
    pub port: u16,
    pub security: MailSecurity,
    /// Empty if the server wants no login.
    pub user: String,
    /// `me@example.com` or `Otterbase <me@example.com>`.
    pub from: String,
}

impl MailServer {
    pub fn problem(&self) -> Option<String> {
        if self.host.trim().is_empty() {
            return Some("Enter the mail server.".into());
        }
        if self.host.contains(|c: char| c.is_whitespace() || c == '/') {
            return Some("The mail server is only a name, such as smtp.example.com.".into());
        }
        if self.port == 0 {
            return Some("Enter the port of the mail server.".into());
        }
        if self.security == MailSecurity::None && !self.user.is_empty() && !self.is_local() {
            return Some("Without encryption, the password could be read on its way.".into());
        }
        match self.from.trim() {
            "" => Some("Enter the address that the mail comes from.".into()),
            from => mailbox(from).err(),
        }
    }

    fn is_local(&self) -> bool {
        let address = self.host.trim_matches(['[', ']']).parse::<IpAddr>();
        self.host == "localhost" || address.is_ok_and(|address| address.is_loopback())
    }

    /// What a password is for.
    pub fn password_target(&self) -> String {
        format!("smtp://{}@{}:{}", self.user, self.host, self.port)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mail {
    pub to: Vec<String>,
    pub subject: String,
    pub text: String,
    pub files: Vec<PathBuf>,
}

fn mailbox(text: &str) -> Result<Mailbox, String> {
    text.parse()
        .map_err(|_| format!("“{text}” isn't a mail address."))
}

/// Reads addresses with commas, semicolons, or lines between them.
pub fn read_addresses(text: &str) -> Result<Vec<String>, String> {
    let parts = text.split([',', ';', '\n']).map(str::trim);
    let parts = parts.filter(|part| !part.is_empty());
    parts
        .map(|part| match part.parse::<Address>() {
            Ok(_) => Ok(part.to_owned()),
            Err(_) => Err(format!("“{part}” isn't a mail address.")),
        })
        .collect()
}

/// Which of these files a mail can take that must not be larger than `limit`
/// bytes, and what to say about the others.
pub fn attachable(files: &[PathBuf], limit: u64) -> (Vec<PathBuf>, Vec<String>) {
    let (mut taken, mut notes, mut size) = (Vec::new(), Vec::new(), 0);
    for path in files {
        let why = match fs::metadata(path) {
            Ok(found) if found.is_dir() => "it is a folder",
            Ok(found) if size + found.len() > limit => "it is too large",
            Ok(found) => {
                size += found.len();
                taken.push(path.clone());
                continue;
            }
            Err(_) => "it can't be read",
        };
        notes.push(format!("Not attached, because {why}: {}", path.display()));
    }
    (taken, notes)
}

fn part(path: &Path) -> Result<SinglePart, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("{} can't be attached: {error}.", path.display()))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let kind = match path.extension().and_then(|extension| extension.to_str()) {
        Some("csv") => "text/csv; charset=utf-8",
        Some("json") => "application/json",
        Some("xlsx") => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        _ => "application/octet-stream",
    };
    let kind = ContentType::parse(kind).map_err(|error| error.to_string())?;
    Ok(Attachment::new(name.into_owned()).body(bytes, kind))
}

fn message(server: &MailServer, mail: &Mail) -> Result<Message, String> {
    let mut builder = Message::builder()
        .from(mailbox(server.from.trim())?)
        .subject(mail.subject.replace(['\r', '\n'], " "));
    if mail.to.is_empty() {
        return Err("Nobody is named who gets the mail.".into());
    }
    for to in &mail.to {
        builder = builder.to(mailbox(to)?);
    }
    let text = SinglePart::plain(mail.text.clone());
    let built = match mail.files.is_empty() {
        true => builder.singlepart(text),
        false => {
            let mut parts = MultiPart::mixed().singlepart(text);
            for path in &mail.files {
                parts = parts.singlepart(part(path)?);
            }
            builder.multipart(parts)
        }
    };
    built.map_err(|error| format!("The mail can't be written: {error}."))
}

/// Hands a mail to the server. This waits, so never call it on the interface
/// thread. The error never holds the password.
pub fn send(server: &MailServer, password: Option<&Password>, mail: &Mail) -> Result<(), String> {
    if let Some(problem) = server.problem() {
        return Err(problem);
    }
    let message = message(server, mail)?;
    let tls = || {
        // Those that the system trusts, as for databases.
        let parameters = TlsParameters::builder(server.host.clone())
            .certificate_store(CertificateStore::Default)
            .build();
        parameters.map_err(|error| format!("TLS can't be used: {error}."))
    };
    let mut transport = SmtpTransport::builder_dangerous(server.host.clone())
        .port(server.port)
        .timeout(Some(TIMEOUT))
        .tls(match server.security {
            MailSecurity::Tls => Tls::Wrapper(tls()?),
            MailSecurity::StartTls => Tls::Required(tls()?),
            MailSecurity::None => Tls::None,
        });
    if !server.user.is_empty() {
        let password = password.ok_or("The password of the mail server isn't known.")?;
        let password = password.reveal().to_owned();
        transport = transport.credentials(Credentials::new(server.user.clone(), password));
    }
    let sent = transport.build().send(&message);
    sent.map(drop).map_err(|error| explain(server, &error))
}

fn explain(server: &MailServer, error: &SmtpError) -> String {
    let place = format!("{}:{}", server.host, server.port);
    let cause = std::error::Error::source(error);
    let detail = cause.map_or_else(|| error.to_string(), ToString::to_string);
    let detail = detail.trim_end_matches('.');
    let io = cause.and_then(|cause| cause.downcast_ref::<io::Error>());
    let refused = io.is_some_and(|error| error.kind() == io::ErrorKind::ConnectionRefused);
    if refused {
        return format!("Nothing answers at {place}. Check the server and the port.");
    }
    if error.is_timeout() {
        return format!("The mail server at {place} doesn't answer.");
    }
    if error.is_permanent() || error.is_transient() {
        return format!("The mail server refused it: {detail}.");
    }
    if server.security == MailSecurity::Tls && detail.contains("InvalidContentType") {
        return format!("The server at {place} starts without encryption. Try STARTTLS.");
    }
    if error.is_tls() || detail.to_lowercase().contains("certificate") {
        return format!("There is no safe connection to {place}: {detail}.");
    }
    format!("The mail server at {place} can't be used: {detail}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> MailServer {
        MailServer {
            host: "smtp.example.com".into(),
            port: 465,
            security: MailSecurity::Tls,
            user: "me".into(),
            from: "Otterbase <me@example.com>".into(),
        }
    }

    #[test]
    fn finds_mistakes() {
        assert_eq!(server().problem(), None);
        let changed = |change: fn(&mut MailServer)| {
            let mut server = server();
            change(&mut server);
            server.problem()
        };
        assert!(changed(|s| s.host = " ".into()).is_some());
        assert!(changed(|s| s.host = "smtp://a".into()).is_some());
        assert!(changed(|s| s.port = 0).is_some());
        assert!(changed(|s| s.from = "me".into()).is_some());
        let open: fn(&mut MailServer) = |s| s.security = MailSecurity::None;
        assert!(changed(open).unwrap().contains("password"));
        let local: fn(&mut MailServer) = |s| {
            (s.security, s.host) = (MailSecurity::None, "127.0.0.1".into());
        };
        assert_eq!(changed(local), None);
        assert!(MailServer::default().problem().is_some());
    }

    #[test]
    fn reads_several_addresses() {
        let read = |text| read_addresses(text);
        assert_eq!(
            read(" a@example.com, b@example.com;\nc@example.com ").unwrap(),
            ["a@example.com", "b@example.com", "c@example.com"]
        );
        assert_eq!(read(" , ").unwrap(), [""; 0]);
        assert!(read("a@example.com b@example.com").is_err());
        assert!(read("nobody").unwrap_err().contains("nobody"));
    }

    #[test]
    fn large_files_stay_out() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str, size| {
            let path = folder.path().join(name);
            fs::write(&path, vec![b'x'; size]).unwrap();
            path
        };
        let files = [
            file("a.csv", 60),
            file("b.csv", 50),
            file("c.csv", 40),
            folder.path().into(),
        ];
        let (taken, notes) = attachable(&files, 100);
        assert_eq!(taken, [files[0].clone(), files[2].clone()]);
        assert_eq!(notes.len(), 2);
        assert!(notes[0].contains("too large") && notes[0].contains("b.csv"));
    }

    #[test]
    fn a_mail_has_its_parts() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("größe.csv");
        fs::write(&path, "a,b\n").unwrap();
        let mail = Mail {
            to: vec!["a@example.com".into(), "b@example.com".into()],
            subject: "Done\r\nBcc: evil@example.com".into(),
            text: "Fine.".into(),
            files: vec![path],
        };
        let text = String::from_utf8(message(&server(), &mail).unwrap().formatted()).unwrap();
        assert!(text.contains("To: a@example.com, b@example.com"), "{text}");
        assert!(!text.contains("\nBcc:"), "{text}");
        assert!(text.contains("text/csv"), "{text}");
        assert!(message(&server(), &Mail::default()).is_err());
    }
}
