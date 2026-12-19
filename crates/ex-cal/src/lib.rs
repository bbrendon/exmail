//! Calendar core for exmail: time zones, recurrence, free/busy, iCalendar, iTIP and iMIP.
//! A pure library: no I/O, no store access.

pub mod booking;
pub mod busy;
mod error;
pub mod goid;
pub mod ical;
pub mod imip;
pub mod itip;
pub mod mapi_recur;
pub mod recur;
pub mod series;
pub mod suggest;
pub mod tz;

pub use error::{Error, Result};
pub use series::{Occurrence, Series, expand, expand_limited, occurrence_busy};
pub use tz::{LocalTime, Transition, Zone};
