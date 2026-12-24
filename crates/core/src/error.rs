use std::fmt;

/// Why a connection couldn't be opened. The message never holds a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectError {
    pub kind: ConnectErrorKind,
    pub message: String,
}

/// What the interface can do about a failed connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectErrorKind {
    /// The URL or a setting makes no sense.
    Invalid,
    /// Nothing answered at the address.
    Unreachable,
    /// The user or password was refused, so asking for another makes sense.
    Authentication,
    /// The server's own rules keep this user out, whatever the password.
    Refused,
    /// The server, or the SSH server before it, couldn't prove who it is.
    Untrusted,
    /// This build can't do what the settings ask for.
    Unsupported,
    /// The server refused for another reason.
    Server,
}

impl ConnectError {
    pub fn new(kind: ConnectErrorKind, message: impl Into<String>) -> Self {
        let message = message.into();
        Self { kind, message }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ConnectErrorKind::Invalid, message)
    }

    pub fn unreachable(message: impl Into<String>) -> Self {
        Self::new(ConnectErrorKind::Unreachable, message)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(ConnectErrorKind::Unsupported, message)
    }
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConnectError {}

/// Why a statement failed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryError {
    /// The whole explanation, ready to show.
    pub message: String,
    /// The server's own code, such as `42P01`.
    pub code: Option<String>,
    /// Where the problem is, as a byte offset into the SQL that was submitted.
    pub offset: Option<usize>,
    /// Which functions were running, innermost first, in the server's words.
    pub context: Option<Box<str>>,
}

impl QueryError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for QueryError {}
