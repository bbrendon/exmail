use std::fmt;

/// Errors of the calendar core. Input from clients is untrusted; parsers return these instead of panicking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Malformed input (iCalendar syntax, binary structures, MIME).
    Parse(String),
    /// A value is syntactically fine but outside what the model supports.
    Unsupported(String),
    /// A required property or argument is missing or inconsistent.
    Invalid(String),
}

impl Error {
    pub(crate) fn parse(s: impl Into<String>) -> Error {
        Error::Parse(s.into())
    }
    pub(crate) fn unsupported(s: impl Into<String>) -> Error {
        Error::Unsupported(s.into())
    }
    pub(crate) fn invalid(s: impl Into<String>) -> Error {
        Error::Invalid(s.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Parse(s) => write!(f, "parse error: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported: {s}"),
            Error::Invalid(s) => write!(f, "invalid: {s}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
