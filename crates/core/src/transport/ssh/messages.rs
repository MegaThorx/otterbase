//! Makes sense of what `ssh` says when it fails.

use crate::{ConnectError, ConnectErrorKind, Question};

/// Why there is no tunnel, from the lines `ssh` wrote.
pub fn failure(lines: &[String], host: &str) -> ConnectError {
    let find = |text: &str| lines.iter().find(|line| line.contains(text));
    if find("REMOTE HOST IDENTIFICATION HAS CHANGED").is_some() {
        return changed_key(lines, host);
    }
    if find("Host key verification failed").is_some() {
        let message = match find("host key is known for") {
            Some(_) => format!(
                "The SSH server {host} isn't known yet, and your SSH configuration refuses \
                 unknown servers."
            ),
            None => format!("The key of the SSH server {host} wasn't confirmed."),
        };
        return ConnectError::new(ConnectErrorKind::Untrusted, message);
    }
    if let Some(line) = find("Permission denied (") {
        return ConnectError::new(
            ConnectErrorKind::Authentication,
            format!("The SSH server didn't let us in. {}", line.trim()),
        );
    }
    let last = lines.iter().rev().map(|line| line.trim()).find(|line| {
        !line.is_empty()
            // These only repeat that something before them failed.
            && !line.starts_with("Connection closed by UNKNOWN")
            && !line.starts_with("**")
            && !line.starts_with("Warning: Permanently added")
    });
    let reason = last.unwrap_or("ssh ended without a reason.");
    ConnectError::unreachable(format!("The SSH tunnel to {host} failed: {reason}"))
}

/// Why there is no tunnel if the user didn't answer.
pub fn unanswered(question: &Question, host: &str) -> ConnectError {
    let (kind, message) = match question {
        Question::HostKey { host, .. } => (
            ConnectErrorKind::Untrusted,
            format!("The key of the SSH server {host} wasn't confirmed."),
        ),
        Question::Ssh { text, .. } => (
            ConnectErrorKind::Authentication,
            format!(
                "SSH got no answer to: {}",
                text.trim_end_matches([':', ' '])
            ),
        ),
        _ => (
            ConnectErrorKind::Authentication,
            format!("The SSH login to {host} was cancelled."),
        ),
    };
    ConnectError::new(kind, message)
}

/// `ssh` refuses to go on, and so do we. Only the user can know whether the
/// new key is right.
fn changed_key(lines: &[String], host: &str) -> ConnectError {
    let kind = lines.iter().find_map(|line| {
        let (_, rest) = line.split_once("fingerprint for the ")?;
        Some(rest.split_once(" key")?.0.to_owned())
    });
    let fingerprint = lines
        .iter()
        .map(|line| line.trim().trim_end_matches('.'))
        .find(|line| line.starts_with("SHA256:"));
    let mut message = format!(
        "The SSH server {host} shows another key than before. Someone may be intercepting the \
         connection, or the server was set up anew."
    );
    if let Some(fingerprint) = fingerprint {
        message.push_str(&format!(
            "\nNew key: {} {fingerprint}",
            kind.unwrap_or_default()
        ));
    }
    let offending = lines.iter().find_map(|line| {
        let (_, place) = line.strip_prefix("Offending ")?.split_once(" key in ")?;
        place.trim().rsplit_once(':')
    });
    if let Some((file, line)) = offending {
        message.push_str(&format!(
            "\nIf you are sure that it is right, remove line {line} from {file} and connect again."
        ));
    }
    ConnectError::new(ConnectErrorKind::Untrusted, message)
}

/// Why the far side couldn't reach the server, if this line says so.
pub fn channel_problem(line: &str) -> Option<String> {
    let (_, reason) = line.split_once("open failed: ")?;
    let reason = reason.trim();
    Some(match reason.split_once(": ") {
        Some(("connect failed", why)) => {
            format!("The SSH server can't reach the database: {why}.")
        }
        Some(("administratively prohibited", _)) => {
            "The SSH server doesn't allow tunnels to the database.".into()
        }
        _ => format!("The SSH server can't reach the database: {reason}."),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_changed_key_is_explained() {
        let error = failure(
            &lines(
                "@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n@@@@@@@@\n\
                 IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!\n\
                 The fingerprint for the ED25519 key sent by the remote host is\n\
                 SHA256:abc/d.\nPlease contact your system administrator.\n\
                 Add correct host key in /home/me/.ssh/known_hosts to get rid of this message.\n\
                 Offending ED25519 key in /home/me/.ssh/known_hosts:7\n\
                 Host key for db has changed and you have requested strict checking.\n\
                 Host key verification failed.",
            ),
            "db",
        );
        assert_eq!(error.kind, ConnectErrorKind::Untrusted);
        assert!(error.message.contains("New key: ED25519 SHA256:abc/d\n"));
        assert!(
            error
                .message
                .contains("remove line 7 from /home/me/.ssh/known_hosts")
        );
    }

    #[test]
    fn other_failures() {
        let denied = failure(&lines("me@db: Permission denied (publickey)."), "db");
        assert_eq!(denied.kind, ConnectErrorKind::Authentication);
        let gone = failure(
            &lines(
                "ssh: connect to host db port 22: Connection refused\n\
                 Connection closed by UNKNOWN port 65535",
            ),
            "db",
        );
        assert_eq!(gone.kind, ConnectErrorKind::Unreachable);
        assert!(gone.message.ends_with("Connection refused"), "{gone}");
    }

    #[test]
    fn channel_problems() {
        let problem = |line| channel_problem(line).unwrap();
        assert_eq!(
            problem("channel 1: open failed: connect failed: Connection refused"),
            "The SSH server can't reach the database: Connection refused."
        );
        assert!(
            problem("channel 1: open failed: administratively prohibited: open failed")
                .contains("doesn't allow")
        );
        assert_eq!(channel_problem("Warning: something"), None);
    }
}
