//! Dates of the list columns in the user's own formats.
//!
//! The UTC value is converted to the user's time zone
//! (`ToUserExDateTime`: `EacRbacPrincipal.UserTimeZone`) and written with `EacRbacPrincipal.DateFormat + " " + EacRbacPrincipal.TimeFormat`
//! in the current culture (month and day names, AM/PM designators, separators of the user's language). The two formats are the
//! user's `MailboxRegionalConfiguration.DateFormat` / `TimeFormat` (OWA user options), else those of the language (`prefs::user_preferences`).

use crate::webforms::regional_ui::Calendar;
use chrono::{Datelike, NaiveDateTime, Timelike};
use ex_http::AppState;
use ex_store::Account;

/// The date, time format, time zone and culture of the executing user.
pub(crate) struct UserTime {
    date: String,
    time: String,
    zone: Option<ex_cal::Zone>,
    cal: Calendar,
}

impl UserTime {
    /// The user's formats (`EacRbacPrincipal`), from the mailbox of `account`.
    pub(crate) async fn of(state: &AppState, account: &Account) -> UserTime {
        let prefs = crate::services::prefs::user_preferences(state, account).await.and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok());
        let get = |k: &str, d: &str| prefs.as_ref().and_then(|p| p.get(k)).and_then(|v| v.as_str()).map_or_else(|| d.to_owned(), str::to_owned);
        let reg = ex_owa::load_regional(state, account).await;
        let cal = match &state.config.owa.client_dir {
            Some(dir) => Calendar::load(dir, reg.culture_or_default()),
            None => Calendar::default(),
        };
        UserTime { date: get("DateFormat", "M/d/yyyy"), time: get("TimeFormat", "h:mm tt"), zone: reg.time_zone.as_deref().and_then(ex_cal::Zone::resolve), cal }
    }

    /// `12/5/2026 1:40 AM` for the shell's UTC text `12/05/2026 09:40:12 AM` (`EcpDateTimeHelper.UtcToUserDateTimeString`).
    pub(crate) fn show(&self, utc: &str) -> Option<String> {
        let d = NaiveDateTime::parse_from_str(utc, "%m/%d/%Y %I:%M:%S %p").ok()?;
        Some(self.show_naive(d))
    }

    /// The same for a UTC date and time.
    pub(crate) fn show_naive(&self, utc: NaiveDateTime) -> String {
        let d = self.zone.as_ref().map_or(utc, |z| z.to_local(utc.and_utc()));
        self.show_as_is(d)
    }

    /// A date and time written in the user's formats as it is, without a time zone conversion (`DateTime.ToString(DateFormat + " " +
    /// TimeFormat)`).
    pub(crate) fn show_as_is(&self, d: NaiveDateTime) -> String {
        // `DateFormat + " " + TimeFormat`
        let pattern = format!("{} {}", self.date, self.time);
        self.cal.format_at(&pattern, (d.year().max(1) as u32, d.month(), d.day(), d.hour(), d.minute(), d.second()))
    }

    #[cfg(test)]
    pub(crate) fn with(date: &str, time: &str, zone: Option<&str>) -> UserTime {
        UserTime { date: date.to_owned(), time: time.to_owned(), zone: zone.and_then(ex_cal::Zone::resolve), cal: Calendar::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::UserTime;

    #[test]
    fn utc_time_is_shown_in_the_users_zone_and_formats() {
        let us = UserTime::with("M/d/yyyy", "h:mm tt", None);
        assert_eq!(us.show("12/05/2026 09:40:12 AM").as_deref(), Some("12/5/2026 9:40 AM"));
        let pacific = UserTime::with("M/d/yyyy", "h:mm tt", Some("Pacific Standard Time"));
        assert_eq!(pacific.show("12/05/2026 09:40:12 AM").as_deref(), Some("12/5/2026 1:40 AM"));
        // another user: other date and 24-hour time formats
        let other = UserTime::with("dd.MM.yyyy", "HH:mm:ss", None);
        assert_eq!(other.show("12/05/2026 09:40:12 PM").as_deref(), Some("05.12.2026 21:40:12"));
        let iso = UserTime::with("yyyy-MM-dd", "H:mm", Some("Pacific Standard Time"));
        assert_eq!(iso.show("12/05/2026 09:40:12 AM").as_deref(), Some("2026-12-05 1:40"));
        assert_eq!(us.show("not a date"), None);
    }
}
