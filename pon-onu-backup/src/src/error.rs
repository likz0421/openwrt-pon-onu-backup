// SPDX-License-Identifier: GPL-2.0-only

use std::fmt;

/// The single error type used across the crate.
///
/// Every variant carries a human-readable message that is safe to display in
/// the LuCI UI. No `unwrap`/`expect` is used on user-controlled data.
#[derive(Debug, Clone)]
pub enum Error {
    Io(String),
    InvalidArgument(String),
    Integrity(String),
    Command { program: String, detail: String },
    Update(String),
    Platform(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(s) => write!(f, "I/O error: {}", s),
            Error::InvalidArgument(s) => write!(f, "Invalid argument: {}", s),
            Error::Integrity(s) => write!(f, "Integrity check failed: {}", s),
            Error::Command { program, detail } => {
                write!(f, "Command '{}' failed: {}", program, detail)
            }
            Error::Update(s) => write!(f, "Update error: {}", s),
            Error::Platform(s) => write!(f, "Platform error: {}", s),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Integrity(format!("JSON parse error: {}", e))
    }
}
