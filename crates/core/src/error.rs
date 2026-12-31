use std::fmt;

/// What went wrong, coarse enough for the UI to decide how to present it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Could not reach the server / open the file.
    Connect,
    /// Wrong credentials.
    Auth,
    /// The database rejected a statement.
    Sql,
    /// Interrupted by a `CancelHandle`.
    Cancelled,
    /// Attempted write on a read-only connection.
    ReadOnly,
    /// A staged edit did not touch exactly one row; the commit was rolled back.
    Conflict,
    /// The connection or its worker is gone.
    Disconnected,
    /// Config file unreadable or malformed.
    Config,
    /// Keychain access failed.
    Secret,
    /// Refused by core policy before reaching the database.
    Refused,
    /// A bug or a broken driver contract.
    Internal,
}

/// An error with everything the UI needs to show it. Owned and `Send`.
#[derive(Clone, Debug, PartialEq)]
pub struct DbError {
    pub kind: ErrorKind,
    pub message: String,
    /// SQLSTATE (pg) or extended result code name (sqlite).
    pub code: Option<String>,
    pub detail: Option<String>,
    pub hint: Option<String>,
    /// 0-based **byte** offset into the text the user submitted.
    pub position: Option<usize>,
}

impl DbError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self { kind, message: message.into(), code: None, detail: None, hint: None, position: None }
    }

    pub fn cancelled() -> Self {
        Self::new(ErrorKind::Cancelled, "cancelled")
    }

    pub fn disconnected() -> Self {
        Self::new(ErrorKind::Disconnected, "connection closed")
    }
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DbError {}

pub type Result<T, E = DbError> = std::result::Result<T, E>;
