//! Meeting processing for exmail.
//!
//! * [`organizer`]: the organizer's side: meeting requests, updates and cancellations sent from calendar
//!   operations.
//! * [`attendant`]: the Calendar Attendant, run at delivery for user mailboxes (the store driver's
//!   `MeetingMessageProcessing`, and `OldMessageDeletion`).
//! * [`booking`]: the Resource Booking Attendant for room and equipment mailboxes with `AutoAccept`.
//! * [`respond`]: the attendee's answers (accept, tentative, decline, remove, with or without sending).
//! * [`birthday`]: the Birthday Assistant, which keeps the Birthdays calendar in step with the contacts.
//! * [`mrm`]: the schedule of the Managed Folder Assistant (messaging records management).
//! * [`reminders`]: the reminder bookkeeping of recurring appointments (`Reminder.Adjust` / `Dismiss` / `Snooze`).
//! * [`repair`]: the Calendar Repair Assistant, which repairs the other side's copy of meetings with RUMs.
//!
//! The server around supplies a [`Host`].

pub mod attendant;
pub mod birthday;
pub mod booking;
pub mod calendar;
pub mod forward;
mod host;
pub mod hours;
pub mod meeting;
pub mod mrm;
pub mod organizer;
pub mod people;
pub mod reminders;
pub mod repair;
pub mod respond;
pub mod settings;

pub use ex_cal::booking::CalendarConfiguration;
pub use host::{BoxFut, DistributionList, Host, MailboxInfo, Standing};
pub use meeting::{MeetingInfo, info_of};

/// Result of the assistants' own work.
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Store(ex_store::Error),
    Cal(ex_cal::Error),
    /// The transport refused or failed to take a message.
    Send(String),
    /// The request does not make sense (organizer answering its own meeting, ...): the Exchange error name.
    Invalid(&'static str, String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Store(e) => write!(f, "{e}"),
            Error::Cal(e) => write!(f, "{e}"),
            Error::Send(e) => write!(f, "send failed: {e}"),
            Error::Invalid(code, m) => write!(f, "{code}: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<ex_store::Error> for Error {
    fn from(e: ex_store::Error) -> Self {
        Error::Store(e)
    }
}

impl From<ex_cal::Error> for Error {
    fn from(e: ex_cal::Error) -> Self {
        Error::Cal(e)
    }
}

#[cfg(test)]
mod tests;
