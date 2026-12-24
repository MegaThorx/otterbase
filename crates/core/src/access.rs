//! What it takes to get into a server: the secrets of one connection, and a
//! way to ask the user for those that are missing.

use std::{
    fmt,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_channel::{Receiver, Sender, bounded, unbounded};
use tokio::{sync::watch, time::Instant};
use uuid::Uuid;

use crate::{Credentials, Outdated, Password};

/// Something only the user can answer, while a connection is being opened.
///
/// Dropping it declines, which ends the attempt.
#[derive(Debug)]
pub struct Prompt {
    /// [`ConnectionProfile::id`](crate::ConnectionProfile::id)
    pub connection: Uuid,
    pub question: Question,
    /// Whether an answer is kept, but for another server than the one the
    /// connection leads to now, so that it isn't used.
    pub is_outdated: bool,
    answer: Sender<Password>,
    /// Closed when nobody waits any more.
    over: Receiver<()>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// The database wants a password.
    Password {
        user: String,
        /// What the server said about the last one.
        refused: Option<String>,
    },
    /// The key of the client certificate is encrypted.
    KeyPassphrase { file: String, refused: bool },
    /// `ssh` wants a password, a passphrase, or a one-time code.
    Ssh { text: String, refused: bool },
    /// Nobody has connected to this SSH server from here before.
    HostKey {
        host: String,
        /// The kind of key and its fingerprint.
        key: String,
    },
    /// `ssh` wants a yes or no to something else.
    Confirm { text: String },
    /// Nothing to answer, for example “touch your security key”. It is over
    /// when [`Prompt::withdrawn`] resolves.
    Notice { text: String },
}

impl Question {
    /// Whether the same question will get the same answer next time. One-time
    /// codes won't.
    pub fn is_lasting(&self) -> bool {
        match self {
            Self::Password { .. } | Self::KeyPassphrase { .. } => true,
            Self::Ssh { text, .. } => {
                let text = text.to_ascii_lowercase();
                (text.contains("password") || text.contains("passphrase"))
                    && !text.contains("one-time")
                    && !text.contains("otp")
            }
            Self::HostKey { .. } | Self::Confirm { .. } | Self::Notice { .. } => false,
        }
    }
}

impl Prompt {
    pub fn answer(self, secret: Password) {
        let _ = self.answer.try_send(secret);
    }

    /// Says yes to [`Question::HostKey`] and [`Question::Confirm`].
    pub fn accept(self) {
        self.answer(Password::new("yes"));
    }

    /// Resolves once nobody waits for the answer any more. The future doesn't
    /// keep the prompt open.
    pub fn withdrawn(&self) -> impl Future<Output = ()> + Send + 'static {
        let over = self.over.clone();
        async move {
            let _ = over.recv().await;
        }
    }
}

/// Where prompts go. Clones lead to the same place.
#[derive(Clone)]
pub struct Prompts {
    to: Sender<Prompt>,
    outdated: Outdated,
}

impl Prompts {
    pub fn new() -> (Self, Receiver<Prompt>) {
        let (tx, rx) = unbounded();
        let prompts = Self {
            to: tx,
            outdated: Outdated::default(),
        };
        (prompts, rx)
    }

    /// For a connection where these secrets can't be used any more, so that
    /// the user learns why they are asked.
    pub fn explaining(self, outdated: Outdated) -> Self {
        Self { outdated, ..self }
    }
}

/// Handed to a driver to open sessions with. Answers are kept in memory for as
/// long as the connection is, so further sessions don't ask again.
pub struct Access {
    connection: Uuid,
    credentials: Mutex<Credentials>,
    prompts: Option<Prompts>,
    /// Questions the user is looking at right now.
    waiting: watch::Sender<usize>,
    /// Whether the user gave an answer that no session was opened with yet.
    is_new: AtomicBool,
    learned: (Sender<()>, Receiver<()>),
}

impl Access {
    pub fn new(connection: Uuid, credentials: Credentials, prompts: Option<Prompts>) -> Self {
        Self {
            connection,
            credentials: Mutex::new(credentials),
            prompts,
            waiting: watch::Sender::new(0),
            is_new: AtomicBool::new(false),
            learned: bounded(1),
        }
    }

    /// A session was opened, so the answers were right.
    pub fn proved(&self) {
        if self.is_new.swap(false, Ordering::Relaxed) {
            // If it is full, somebody is about to look anyway.
            let _ = self.learned.0.try_send(());
        }
    }

    /// Gets something each time that answers have proved to be right.
    pub fn learned(&self) -> Receiver<()> {
        self.learned.1.clone()
    }

    pub fn credentials(&self) -> MutexGuard<'_, Credentials> {
        self.credentials
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` if the user declined, or if there is nobody to ask.
    pub async fn ask(&self, question: Question) -> Option<Password> {
        let prompts = self.prompts.as_ref()?;
        let (tx, answer) = bounded(1);
        let (_open, over) = bounded(1);
        let is_outdated = match &question {
            Question::Password { refused: None, .. } => prompts.outdated.password,
            Question::Ssh { refused: false, .. } => prompts.outdated.ssh && question.is_lasting(),
            _ => false,
        };
        let prompt = Prompt {
            connection: self.connection,
            is_outdated,
            question,
            answer: tx,
            over,
        };
        prompts.to.try_send(prompt).ok()?;
        let _waiting = Waiting::start(&self.waiting);
        let answer = answer.recv().await.ok()?;
        self.is_new.store(true, Ordering::Relaxed);
        Some(answer)
    }

    /// Runs `work` for at most this long, or `None`. The time the user takes
    /// to answer doesn't count.
    pub async fn within<T>(
        &self,
        limit: Option<Duration>,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let Some(mut left) = limit else {
            return Some(work.await);
        };
        let mut work = std::pin::pin!(work);
        let mut waiting = self.waiting.subscribe();
        loop {
            let started = Instant::now();
            // The sender is part of `self`, so waiting for it can't fail.
            tokio::select! {
                done = &mut work => return Some(done),
                () = tokio::time::sleep(left) => return None,
                _ = waiting.wait_for(|questions| *questions > 0) => {}
            }
            left = left.saturating_sub(started.elapsed());
            tokio::select! {
                done = &mut work => return Some(done),
                _ = waiting.wait_for(|questions| *questions == 0) => {}
            }
        }
    }
}

impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Access").finish_non_exhaustive()
    }
}

/// Counts a question for as long as it is open.
struct Waiting<'a>(&'a watch::Sender<usize>);

impl<'a> Waiting<'a> {
    fn start(count: &'a watch::Sender<usize>) -> Self {
        count.send_modify(|count| *count += 1);
        Self(count)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|count| *count -= 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notice() -> Question {
        Question::Notice { text: "a".into() }
    }

    #[tokio::test(start_paused = true)]
    async fn the_user_may_take_longer_than_the_network() {
        let (prompts, asked) = Prompts::new();
        let access = Access::new(Uuid::nil(), Credentials::default(), Some(prompts));
        let limit = Some(Duration::from_secs(1));
        let user = async {
            let prompt = asked.recv().await.unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
            prompt.accept();
        };
        let (answer, ()) = tokio::join!(access.within(limit, access.ask(notice())), user);
        assert_eq!(answer.unwrap().unwrap().reveal(), "yes");
        let never = std::future::pending::<()>();
        assert_eq!(access.within(limit, never).await, None);
    }

    #[tokio::test]
    async fn prompts_can_be_declined_and_withdrawn() {
        let (prompts, asked) = Prompts::new();
        let access = Access::new(Uuid::nil(), Credentials::default(), Some(prompts));
        let decline = async { drop(asked.recv().await) };
        assert_eq!(tokio::join!(access.ask(notice()), decline).0, None);
        let stopped = tokio::time::timeout(Duration::ZERO, access.ask(notice())).await;
        assert!(stopped.is_err());
        asked.recv().await.unwrap().withdrawn().await;
    }

    #[test]
    fn one_time_codes_are_not_kept() {
        let ask = |text: &str| Question::Ssh {
            text: text.into(),
            refused: false,
        };
        assert!(ask("otter@host's password: ").is_lasting());
        assert!(ask("Enter passphrase for key '/a': ").is_lasting());
        assert!(!ask("(otter@host) Verification code: ").is_lasting());
        assert!(!ask("(otter@host) One-time password: ").is_lasting());
    }
}
