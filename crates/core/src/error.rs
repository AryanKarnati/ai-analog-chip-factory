//! The one error type of the factory.
//!
//! Python raised ValueError, KeyError, LeaseLost and Unavailable. Here each is a variant, and the text of each is one
//! plain sentence for a person.

use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// A rule says no (Python's ValueError). The web server answers 409 or 422 with this text.
    Invalid(String),
    /// There is no such order, task or entry (Python's KeyError). The text is the name that was not found.
    NotFound(String),
    /// The loop no longer holds the task's lease: it ran out, or the task went to another loop. The loop stops quietly.
    LeaseLost(String),
    /// An agent service could not work (usage limit, not logged in, outage). The task is held, never failed.
    /// `cost_usd`: what the calls before it cost (a council whose later seats could not work).
    Unavailable { reason: String, retry_at: Option<f64>, cost_usd: f64 },
    /// Anything else that went wrong: the database, the disk, a program that would not start.
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn invalid(text: impl Into<String>) -> Error {
        Error::Invalid(text.into())
    }
    pub fn not_found(name: impl Into<String>) -> Error {
        Error::NotFound(name.into())
    }
    pub fn other(text: impl Into<String>) -> Error {
        Error::Other(text.into())
    }
    /// The name of the error for the log, as the Python factory wrote it.
    pub fn kind(&self) -> &'static str {
        match self {
            Error::Invalid(_) => "ValueError",
            Error::NotFound(_) => "KeyError",
            Error::LeaseLost(_) => "LeaseLost",
            Error::Unavailable { .. } => "Unavailable",
            Error::Other(_) => "Error",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Invalid(t) | Error::NotFound(t) | Error::LeaseLost(t) | Error::Other(t) => f.write_str(t),
            Error::Unavailable { reason, .. } => f.write_str(reason),
        }
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Error {
        Error::Other(format!("the database: {e}"))
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Other(e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Error {
        Error::Other(format!("JSON: {e}"))
    }
}
