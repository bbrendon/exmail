#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found")]
    NotFound,
    #[error("already exists: {0}")]
    Conflict(String),
    #[error("invalid: {0}")]
    Invalid(String),
    /// A change a check refused; the text is what the client is told.
    #[error("{0}")]
    Refused(String),
    /// The mailbox (or its Recoverable Items) is over a quota limit.
    #[error("quota exceeded: {0}")]
    QuotaExceeded(crate::QuotaKind),
    /// The mailbox already got this message (same Message-ID and Date).
    #[error("the message was already delivered to this mailbox")]
    DuplicateDelivery,
    /// A hold keeps what was to be destroyed: it is in Recoverable Items\Purges already, or there is no folder to keep it in.
    #[error("the mailbox is on hold: the item can't be destroyed")]
    Held,
    /// A change of an item in Recoverable Items of a held mailbox; the text names the tracked properties it touched.
    #[error("the mailbox is on hold: items in Recoverable Items can't be changed ({0})")]
    DumpsterUpdate(String),
    #[error("database: {0}")]
    Db(#[from] sqlx::Error),
    #[error("migration: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

impl Error {
    /// Of a message that reports a failure of the store itself (not a refusal or a missing object), the part that can
    /// be logged: a JSON or decoding error may quote the stored value, so only its kind is.
    pub fn fault_of(message: &str) -> Option<&str> {
        if message.starts_with("database: error returned from database: ") || message.starts_with("database: pool ") || message.starts_with("io: ") {
            Some(message)
        } else {
            ["database", "migration", "json"].into_iter().find(|kind| message.strip_prefix(kind).is_some_and(|rest| rest.starts_with(": ")))
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::Error;

    #[test]
    fn faults_are_told_from_refusals_and_values_stay_out() {
        let locked = "database: error returned from database: (code: 5) database is locked";
        assert_eq!(Error::fault_of(locked), Some(locked));
        assert_eq!(Error::fault_of("json: invalid type: string \"hunter2\", expected u64"), Some("json"));
        assert_eq!(Error::fault_of("database: error occurred while decoding column 0: hunter2"), Some("database"));
        for refusal in [Error::NotFound.to_string(), Error::Conflict("x".into()).to_string(), Error::Refused("The list is too long.".into()).to_string()] {
            assert_eq!(Error::fault_of(&refusal), None, "{refusal}");
        }
    }
}
