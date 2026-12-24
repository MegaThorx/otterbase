//! Lets `ssh` ask its questions in the app instead of a terminal.
//!
//! `ssh` starts the program named in `SSH_ASKPASS` with the question as its
//! argument, and reads the answer from its output. That program is this one
//! again: it passes the question on to the running app through a socket that
//! only the user can open. An answer is never in an argument, a variable, or a
//! file.

use std::{path::PathBuf, sync::OnceLock};

/// Names the socket. Set only for the `ssh` processes we start.
const SOCKET: &str = "OTTERBASE_ASKPASS";

static HELPER: OnceLock<PathBuf> = OnceLock::new();

/// Call this first in `main`. If `ssh` started this process to ask something,
/// it does that and never returns.
pub fn answer_if_asked() {
    if let Some(socket) = std::env::var_os(SOCKET) {
        std::process::exit(helper::run(&socket));
    }
    // Looked up now, as the file may be replaced by an update later.
    if let Ok(program) = std::env::current_exe() {
        let _ = HELPER.set(program);
    }
}

/// Uses another program that calls [`answer_if_asked`], for programs that
/// don't themselves.
pub fn set_helper(program: PathBuf) {
    let _ = HELPER.set(program);
}

pub(super) use server::{listen, serve};

/// The side that `ssh` starts.
mod helper {
    use std::{
        ffi::OsStr,
        io::{Read as _, Write as _},
    };

    use crate::socket::connect_pipe;

    pub fn run(socket: &OsStr) -> i32 {
        let question = std::env::args().nth(1).unwrap_or_default();
        let hint = std::env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
        match ask(socket, &hint, &question) {
            Ok(Some(answer)) => {
                let mut out = std::io::stdout().lock();
                let written = out.write_all(&answer).and_then(|()| out.write_all(b"\n"));
                i32::from(written.and_then(|()| out.flush()).is_err())
            }
            Ok(None) | Err(_) => 1,
        }
    }

    fn ask(socket: &OsStr, hint: &str, question: &str) -> std::io::Result<Option<Vec<u8>>> {
        let mut stream = connect_pipe(socket)?;
        write!(stream, "{hint}\0{question}\0")?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply)?;
        // The first byte says whether there is an answer at all.
        Ok((reply.first() == Some(&b'+')).then(|| reply.split_off(1)))
    }
}

/// The side that runs in the app.
mod server {
    use std::{
        collections::HashSet,
        io,
        path::Path,
        sync::{Arc, Mutex, PoisonError},
    };

    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        process::Command,
        sync::mpsc::UnboundedSender,
        task::JoinSet,
    };

    use super::{HELPER, SOCKET};
    use crate::{Access, Password, Question, socket::PipeListener, transport::BoxIo};

    const MAX_QUESTION: u64 = 16 << 10;

    /// Something was asked, but got no answer.
    #[derive(Debug)]
    pub struct Asked(pub Question);

    /// Makes `command` ask through this socket.
    pub fn listen(command: &mut Command, socket: &Path) -> io::Result<PipeListener> {
        let helper = match HELPER.get() {
            Some(helper) => helper.clone(),
            None => std::env::current_exe()?,
        };
        let listener = PipeListener::open(socket)?;
        command
            .env("SSH_ASKPASS", helper)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(SOCKET, listener.name());
        Ok(listener)
    }

    /// Answers questions until it is dropped. Those without an answer go to
    /// `declined`.
    pub async fn serve(
        mut listener: PipeListener,
        access: Arc<Access>,
        declined: UnboundedSender<Asked>,
    ) {
        let seen = Arc::new(Mutex::new(HashSet::new()));
        let mut open = JoinSet::new();
        loop {
            tokio::select! {
                Ok(stream) = listener.accept() => {
                    let (access, seen) = (access.clone(), seen.clone());
                    let declined = declined.clone();
                    open.spawn(async move {
                        // The helper can go away at any time. That is its way
                        // to say that the question is moot.
                        let _ = reply(stream, &access, &seen, &declined).await;
                    });
                }
                Some(_) = open.join_next() => {}
                else => return,
            }
        }
    }

    async fn reply(
        stream: BoxIo,
        access: &Access,
        seen: &Mutex<HashSet<String>>,
        declined: &UnboundedSender<Asked>,
    ) -> io::Result<()> {
        let (reader, mut writer) = tokio::io::split(stream);
        let mut reader = tokio::io::BufReader::new(reader.take(MAX_QUESTION));
        let hint = read_text(&mut reader).await?;
        let text = read_text(&mut reader).await?.trim().to_owned();
        let refused = {
            let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
            !seen.insert(text.clone())
        };
        let question = question(&hint, &text, refused);
        let answer = tokio::select! {
            answer = answer(&question, &text, access) => answer,
            _ = reader.read_u8() => return Ok(()),
        };
        match answer {
            Some(answer) => {
                writer.write_all(b"+").await?;
                writer.write_all(answer.reveal().as_bytes()).await
            }
            None => {
                let _ = declined.send(Asked(question));
                writer.write_all(b"-").await
            }
        }
    }

    async fn read_text(
        reader: &mut (impl tokio::io::AsyncBufReadExt + Unpin),
    ) -> io::Result<String> {
        let mut bytes = Vec::new();
        reader.read_until(0, &mut bytes).await?;
        bytes.pop();
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn answer(question: &Question, text: &str, access: &Access) -> Option<Password> {
        if let Question::Ssh { refused, .. } = question {
            let known = access.credentials().ssh.remove(text);
            if let Some(known) = known.filter(|_| !refused) {
                access
                    .credentials()
                    .ssh
                    .insert(text.to_owned(), known.clone());
                return Some(known);
            }
        }
        let answer = access.ask(question.clone()).await?;
        if matches!(question, Question::Ssh { .. }) && question.is_lasting() {
            access
                .credentials()
                .ssh
                .insert(text.to_owned(), answer.clone());
        }
        Some(answer)
    }

    pub(super) fn question(hint: &str, text: &str, refused: bool) -> Question {
        let plain = text.trim().to_owned();
        if hint == "none" {
            return Question::Notice { text: plain };
        }
        if text.contains("(yes/no") {
            return match host_key(text) {
                Some((host, key)) => Question::HostKey { host, key },
                None => Question::Confirm { text: plain },
            };
        }
        if hint == "confirm" {
            return Question::Confirm { text: plain };
        }
        Question::Ssh {
            text: plain,
            refused,
        }
    }

    /// Reads “The authenticity of host 'name (address)' can't be established.”
    /// and the line with the fingerprint after it.
    fn host_key(text: &str) -> Option<(String, String)> {
        let (_, rest) = text.split_once("authenticity of host '")?;
        let (host, rest) = rest.split_once("' can't be established")?;
        // The address says nothing new if it is all there is.
        let host = match host.split_once(" (") {
            Some((name, address)) if address.strip_suffix(')') == Some(name) => name,
            // Behind a jump host, ssh doesn't know it.
            Some((name, "<no hostip for proxy command>)")) => name,
            _ => host,
        };
        let line = rest.lines().find(|line| line.contains(" fingerprint is"))?;
        let (kind, fingerprint) = line.split_once(" key fingerprint is")?;
        let fingerprint = fingerprint.trim_matches([':', ' ', '.']);
        Some((host.to_owned(), format!("{} {fingerprint}", kind.trim())))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn understands_what_ssh_asks() {
            let text = "The authenticity of host '[127.0.0.1]:2222 ([127.0.0.1]:2222)' can't be \
                        established.\nED25519 key fingerprint is: SHA256:abc/d+e\nThis key is not \
                        known by any other names.\nAre you sure you want to continue connecting \
                        (yes/no/[fingerprint])? ";
            let older = text.replace("is: SHA256:abc/d+e", "is SHA256:abc/d+e.");
            for text in [text, &older] {
                let expected = Question::HostKey {
                    host: "[127.0.0.1]:2222".into(),
                    key: "ED25519 SHA256:abc/d+e".into(),
                };
                assert_eq!(question("", text, false), expected);
            }
            let jumped = text.replace("([127.0.0.1]:2222)", "(<no hostip for proxy command>)");
            assert!(matches!(
                question("", &jumped, false),
                Question::HostKey { host, .. } if host == "[127.0.0.1]:2222"
            ));
            assert_eq!(
                question("", "me@host's password: ", true),
                Question::Ssh {
                    text: "me@host's password:".into(),
                    refused: true
                }
            );
            let touch = "Confirm user presence for key ED25519-SK SHA256:abc";
            assert_eq!(
                question("none", touch, false),
                Question::Notice { text: touch.into() }
            );
            assert!(matches!(
                question("confirm", "Allow it?", false),
                Question::Confirm { .. }
            ));
        }
    }
}
