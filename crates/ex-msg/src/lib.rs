//! Outlook `.msg` files: a Compound File ([`cfb`], MS-CFB) holding a message in the MS-OXMSG layout ([`msg`]).
//!
//! No dependencies and no knowledge of the mailbox: the caller describes the message ([`msg::Message`]) and gets the bytes.

pub mod cfb;
pub mod msg;

/// Why a file could not be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The content would not fit in the byte limit the caller set.
    TooLarge,
    /// More entries or a deeper nesting than a file may hold.
    TooMany,
    /// A storage holds two entries of one name, or a name is empty or longer than 31 UTF-16 units.
    BadName(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::TooLarge => f.write_str("message too large for a .msg file"),
            Error::TooMany => f.write_str("too many entries or too deep a nesting"),
            Error::BadName(n) => write!(f, "bad entry name {n:?}"),
        }
    }
}

impl std::error::Error for Error {}
