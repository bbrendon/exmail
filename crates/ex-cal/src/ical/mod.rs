//! iCalendar (RFC 5545) parsing and generation, the `VTIMEZONE` forms, and the mapping to
//! [`ex_pim::CalendarItem`] (MS-OXCICAL behaviour).

pub mod lex;
pub mod map;
pub mod model;
pub mod vtimezone;

pub use lex::{Component, Param, Property};
pub use map::{ExportOptions, ImportOptions, Imported, TzidStyle, calendar_from_item, import_rejection, items_from_calendar, master_event_with_zones, occurrence_event, partstat_of, response_of, timezones_for};
pub use model::{Alarm, CalAddress, Calendar, DateValue, Event, Method, Trigger, ZoneResolver};

/// `PRODID` written by this library: what Exchange 2016/2019 still writes.
pub const PRODID: &str = "Microsoft Exchange Server 2010";
