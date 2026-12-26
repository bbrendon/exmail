//! What the options controls read from the executing user's session while a page renders: the time format (`RbacPrincipal.TimeFormat`),
//! the date format (`EacRbacPrincipal.DateFormat`), the first day of the week (`LocalSession.WeekStartDay`, the calendar configuration)
//! and the current time in the user's time zone (`ExDateTime.GetNow(EcpDateTimeHelper.GetCurrentUserTimeZone())`). The values are the
//! ones of `Get-MailboxRegionalConfiguration` and `Get-MailboxCalendarConfiguration` (`OWA.UserOptions` of the mailbox).

use chrono::Utc;
use ex_http::AppState;
use ex_store::Account;

/// The `UserPreferences` answer of the page engine: JSON with `TimeFormat`, `DateFormat`, `WeekStartDay` and `Today`.
pub async fn user_preferences(state: &AppState, account: &Account) -> Option<String> {
    let reg = ex_owa::load_regional(state, account).await;
    let culture = reg.culture_or_default().to_owned();
    let first = |l: &str| l.split(", ").next().unwrap_or_default().to_owned();
    let (dates, times) = ex_directory::culture_formats::lookup(&culture).map_or_else(|| ("M/d/yyyy".to_owned(), "h:mm tt".to_owned()), |(d, t)| (first(d), first(t)));
    let date = ex_owa::option_text(state, account, "dateformat").await.filter(|s| !s.is_empty()).unwrap_or(dates);
    let time = ex_owa::option_text(state, account, "timeformat").await.filter(|s| !s.is_empty()).unwrap_or(times);
    // `MailboxCalendarConfiguration.WeekStartDay`: a stored value outside the enumeration reads as Sunday
    let week = ex_owa::calendar_week_start(state, account).await;
    let zone = reg.time_zone.as_deref().and_then(ex_cal::Zone::resolve).unwrap_or_else(ex_cal::Zone::utc);
    let today = zone.to_local(Utc::now()).format("%Y/%m/%d %H:%M:%S").to_string();
    Some(serde_json::json!({"TimeFormat": time, "DateFormat": date, "WeekStartDay": week, "Today": today}).to_string())
}
