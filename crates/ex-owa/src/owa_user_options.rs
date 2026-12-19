//! Where Exchange keeps the mail options and the working hours, and how OWA reads them back.
//!
//! - Mail options (`Get/Set-MailboxMessageConfiguration`) are entries of the `OWA.UserOptions` user configuration
//!   dictionary. EWS `GetUserConfiguration` shows the same
//!   entries, and `GetOwaUserConfiguration`'s `UserOptions` reads them (`UserOptionPropertySchema`).
//! - Working hours are the `IPM.Configuration.WorkHours` message of the Calendar (`Store::working_hours`
//!
//! exmail kept both in account settings of its own before (`owa.message_options`, the working-hours members of
//! `owa.calendar_options`); [`crate::options_migration`] copies them over once, those settings are no longer read.

use ex_http::AppState;
use ex_store::{Account, WorkHoursZone, WorkingHours, ZoneTransition};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Bool,
    Int,
    Str,
}

/// `MailboxMessageConfiguration` member, `OWA.UserOptions` key, stored type.
pub(crate) const MESSAGE_OPTIONS: &[(&str, &str, Kind)] = &[
    ("AfterMoveOrDeleteBehavior", "nextselection", Kind::Int),
    ("NewItemNotification", "newitemnotify", Kind::Int),
    ("EmptyDeletedItemsOnLogoff", "emptydeleteditemsonlogoff", Kind::Bool),
    ("AutoAddSignature", "autoaddsignature", Kind::Bool),
    ("AutoAddSignatureOnReply", "autoaddsignatureonreply", Kind::Bool),
    ("SignatureText", "signaturetext", Kind::Str),
    ("SignatureHtml", "signaturehtml", Kind::Str),
    ("AutoAddSignatureOnMobile", "autoaddsignatureonmobile", Kind::Bool),
    ("SignatureTextOnMobile", "signaturetextonmobile", Kind::Str),
    ("UseDefaultSignatureOnMobile", "usedesktopsignature", Kind::Bool),
    ("DefaultFontName", "composefontname", Kind::Str),
    ("DefaultFontSize", "composefontsize", Kind::Int),
    ("DefaultFontColor", "composefontcolor", Kind::Str),
    ("DefaultFontFlags", "composefontflags", Kind::Int),
    ("AlwaysShowBcc", "alwaysshowbcc", Kind::Bool),
    ("AlwaysShowFrom", "alwaysshowfrom", Kind::Bool),
    ("DefaultFormat", "composemarkup", Kind::Int),
    ("ReadReceiptResponse", "readreceipt", Kind::Int),
    ("PreviewMarkAsReadBehavior", "previewmarkasread", Kind::Int),
    ("PreviewMarkAsReadDelaytime", "markasreaddelaytime", Kind::Int),
    ("ConversationSortOrder", "ConversationSortOrder", Kind::Int),
    ("ShowConversationAsTree", "ShowTreeInListView", Kind::Bool),
    ("HideDeletedItems", "HideDeletedItems", Kind::Bool),
    ("SendAddressDefault", "sendaddressdefault", Kind::Str),
    ("EmailComposeMode", "EmailComposeMode", Kind::Int),
    ("CheckForForgottenAttachments", "CheckForForgottenAttachments", Kind::Bool),
    ("LinkPreviewEnabled", "LinkPreviewEnabled", Kind::Bool),
    ("PreferAccessibleContent", "PreferAccessibleContent", Kind::Bool),
];

/// `ConversationSortOrder` by name.
const SORT_ORDERS: &[(&str, i64)] = &[
    ("Chronological", 1),
    ("Tree", 2),
    ("NewestOnTop", 4),
    ("NewestOnBottom", 8),
    ("ChronologicalNewestOnTop", 5),
    ("ChronologicalNewestOnBottom", 9),
    ("TreeNewestOnBottom", 10),
];

/// The value of a dictionary entry (`{"type": .., "values": [..]}`) as `kind`; `None` when it has another type
pub(crate) fn typed(kind: Kind, key: &str, entry: &Value) -> Option<Value> {
    let raw = entry["values"][0].as_str()?;
    match (kind, entry["type"].as_str()?) {
        (Kind::Bool, "Boolean") => match raw.trim().to_ascii_lowercase().as_str() {
            "true" => Some(json!(true)),
            "false" => Some(json!(false)),
            _ => None,
        },
        (Kind::Int, "Integer32" | "UnsignedInteger32" | "Integer64" | "UnsignedInteger64" | "Byte") => raw.trim().parse::<i64>().ok().map(Value::from),
        (Kind::Int, "String") if key == "ConversationSortOrder" => SORT_ORDERS.iter().find(|(n, _)| n.eq_ignore_ascii_case(raw.trim())).map(|(_, v)| json!(v)),
        (Kind::Str, "String") => Some(json!(raw)),
        _ => None,
    }
}

/// The stored form of a value: (type, text) as `ConvertValueToStore` writes it; `None` when it is not of `kind`.
pub(crate) fn stored_form(kind: Kind, v: &Value) -> Option<(&'static str, String)> {
    match (kind, v) {
        (Kind::Bool, Value::Bool(b)) => Some(("Boolean", b.to_string())),
        (Kind::Int, Value::Number(n)) => n.as_i64().filter(|n| i32::try_from(*n).is_ok()).map(|n| ("Integer32", n.to_string())),
        (Kind::Str, Value::String(s)) => Some(("String", s.clone())),
        _ => None,
    }
}

async fn entries(state: &AppState, acct: &Account) -> Vec<(String, Value)> {
    ex_ews::mailbox_option_entries(&state.store, acct.id).await.unwrap_or_default()
}

/// `Get-MailboxMessageConfiguration`: the schema defaults, with what the dictionary holds.
pub async fn message_options(state: &AppState, acct: &Account) -> Map<String, Value> {
    let mut out = match crate::clientcalls::message_defaults() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let dict = entries(state, acct).await;
    for (member, key, kind) in MESSAGE_OPTIONS {
        if let Some(v) = dict.iter().find(|(k, _)| k == key).and_then(|(_, e)| typed(*kind, key, e)) {
            out.insert((*member).to_owned(), v);
        }
    }
    out
}

/// `Set-MailboxMessageConfiguration`: writes the given members (by `MailboxMessageConfiguration` name) into the dictionary,
/// all in one save; members that are not message options or not of their type are left out.
pub async fn set_message_options(state: &AppState, acct: &Account, values: &[(String, Value)]) -> Result<(), ex_store::Error> {
    let mut out: Vec<(&str, &str, String)> = Vec::new();
    for (member, v) in values {
        if let Some((_, key, kind)) = MESSAGE_OPTIONS.iter().find(|(m, _, _)| m == member)
            && let Some((ty, text)) = stored_form(*kind, v)
        {
            out.push((key, ty, text));
        }
    }
    if out.is_empty() {
        return Ok(());
    }
    let borrowed: Vec<(&str, &str, &str)> = out.iter().map(|(k, t, v)| (*k, *t, v.as_str())).collect();
    ex_ews::set_mailbox_options(&state.store, acct.id, &borrowed).await
}

/// How a dictionary entry shows in `UserOptionsType` (the boot `UserOptions`): the same value, or the name of an enumeration.
enum Boot {
    Same(Kind),
    Enum(&'static [&'static str]),
    /// Only these values, by name; any other keeps the default (`ValidateIntCollection`).
    Values(&'static [(i64, &'static str)]),
}

/// The `OWA.UserOptions` entries of the mail options that `GetOwaUserConfiguration`'s `UserOptions` shows.
const BOOT_OPTIONS: &[(&str, &str, Boot)] = &[
    ("composefontname", "ComposeFontName", Boot::Same(Kind::Str)),
    ("composefontsize", "ComposeFontSize", Boot::Same(Kind::Int)),
    ("composefontcolor", "ComposeFontColor", Boot::Same(Kind::Str)),
    ("composefontflags", "ComposeFontFlags", Boot::Same(Kind::Int)),
    ("composemarkup", "ComposeMarkup", Boot::Enum(&["Html", "PlainText"])),
    ("autoaddsignature", "AutoAddSignature", Boot::Same(Kind::Bool)),
    ("autoaddsignatureonreply", "AutoAddSignatureOnReply", Boot::Same(Kind::Bool)),
    ("autoaddsignatureonmobile", "AutoAddSignatureOnMobile", Boot::Same(Kind::Bool)),
    ("signaturetextonmobile", "SignatureTextOnMobile", Boot::Same(Kind::Str)),
    ("usedesktopsignature", "UseDesktopSignature", Boot::Same(Kind::Bool)),
    ("alwaysshowbcc", "AlwaysShowBcc", Boot::Same(Kind::Bool)),
    ("alwaysshowfrom", "AlwaysShowFrom", Boot::Same(Kind::Bool)),
    ("previewmarkasread", "PreviewMarkAsRead", Boot::Enum(&["Delayed", "OnSelectionChange", "Never"])),
    ("markasreaddelaytime", "MarkAsReadDelaytime", Boot::Same(Kind::Int)),
    ("readreceipt", "ReadReceipt", Boot::Enum(&["DoNotAutomaticallySend", "AlwaysSend", "NeverSend"])),
    ("nextselection", "NextSelection", Boot::Enum(&["Previous", "Next", "ReturnToView"])),
    ("emptydeleteditemsonlogoff", "EmptyDeletedItemsOnLogoff", Boot::Same(Kind::Bool)),
    ("ShowTreeInListView", "ShowTreeInListView", Boot::Same(Kind::Bool)),
    ("ConversationSortOrder", "ConversationSortOrder", Boot::Values(&[(5, "ChronologicalNewestOnTop"), (9, "ChronologicalNewestOnBottom")])),
    ("HideDeletedItems", "HideDeletedItems", Boot::Same(Kind::Bool)),
    ("sendaddressdefault", "SendAddressDefault", Boot::Same(Kind::Str)),
    ("EmailComposeMode", "EmailComposeMode", Boot::Enum(&["Inline", "SeparateForm"])),
    ("CheckForForgottenAttachments", "CheckForForgottenAttachments", Boot::Same(Kind::Bool)),
    ("LinkPreviewEnabled", "LinkPreviewEnabled", Boot::Same(Kind::Bool)),
    ("PreferAccessibleContent", "PreferAccessibleContent", Boot::Same(Kind::Bool)),
];

/// The mail options of the dictionary in the boot `UserOptions` (lab: `previewmarkasread` 2 is `"Never"`, `readreceipt` 1
/// `"AlwaysSend"`, `nextselection` 2 `"ReturnToView"`, the compose font as stored).
pub(crate) async fn apply_message_options(state: &AppState, acct: &Account, u: &mut Value) {
    let dict = entries(state, acct).await;
    let Some(m) = u.as_object_mut() else { return };
    for (key, member, how) in BOOT_OPTIONS {
        let Some((_, e)) = dict.iter().find(|(k, _)| k == key) else { continue };
        let v = match how {
            Boot::Same(kind) => typed(*kind, key, e),
            Boot::Enum(names) => typed(Kind::Int, key, e).and_then(|n| n.as_u64()).and_then(|n| names.get(n as usize)).map(|n| json!(n)),
            Boot::Values(valid) => {
                let n = typed(Kind::Int, key, e).and_then(|n| n.as_i64());
                Some(json!(valid.iter().find(|(v, _)| Some(*v) == n).unwrap_or(&valid[0]).1))
            }
        };
        if let Some(v) = v {
            m.insert((*member).to_owned(), v);
        }
    }
}

/// `GetEmailSignature.GetSetting`: the mobile signature members and the desktop text (`UserOptionsType` defaults: add
/// the signature, use the desktop one).
pub(crate) async fn email_signature(state: &AppState, acct: &Account) -> Value {
    let o = message_options(state, acct).await;
    let text = |k: &str| o.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map_or(Value::Null, |s| json!(s));
    json!({
        "AutoAddSignature": o.get("AutoAddSignatureOnMobile").and_then(Value::as_bool).unwrap_or(true),
        "SignatureText": text("SignatureTextOnMobile"),
        "UseDesktopSignature": o.get("UseDefaultSignatureOnMobile").and_then(Value::as_bool).unwrap_or(true),
        "DesktopSignatureText": text("SignatureText"),
    })
}

// ------------------------------------------------------------------------------------------------------------ working hours

/// `WorkingHoursSchema` defaults: Monday to Friday, 8:00 to 17:00 (and `WorkingHoursTimeZone` Pacific Standard Time).
pub const DEFAULT_WORK_DAYS: u8 = 62;
pub const DEFAULT_WORK_START: u16 = 480;
pub const DEFAULT_WORK_END: u16 = 1020;
pub const DEFAULT_WORK_ZONE: &str = "Pacific Standard Time";

/// The `WorkHoursVersion1/TimeZone` of a Windows zone (`StorageWorkingHours.Create(ExTimeZone ...)`): the zone's bias and
/// its current daylight saving rule as `SYSTEMTIME`s (`ChangeDate.Date` is `yy/MM/dd`, the day being the week of the month).
pub fn work_hours_zone(name: &str) -> WorkHoursZone {
    use chrono::Datelike;
    let year = chrono::Utc::now().year();
    let rules = ex_cal::Zone::resolve(name).map(|z| z.to_rules(year)).unwrap_or_default();
    let rule = rules.rules.iter().rev().find(|r| r.from_year <= year).or(rules.rules.first()).cloned().unwrap_or_default();
    let dst = rule.standard_start.is_some() && rule.daylight_start.is_some();
    let transition = |bias: i32, t: Option<&ex_pim::ZoneTransition>| match t.filter(|_| dst) {
        Some(t) => ZoneTransition {
            bias,
            time: format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second),
            date: format!("{:02}/{:02}/{:02}", t.year.unwrap_or(0) % 100, t.month, t.day.unwrap_or(t.week)),
            day_of_week: t.weekday as i16,
        },
        None => ZoneTransition { bias: 0, time: "00:00:00".into(), date: "00/00/00".into(), day_of_week: 0 },
    };
    WorkHoursZone { name: name.to_owned(), bias: rule.bias, standard: transition(rule.standard_bias, rule.standard_start.as_ref()), daylight: transition(rule.daylight_bias, rule.daylight_start.as_ref()) }
}

/// The id and name of the zone built from stored rules when the working hours' zone is not one of the server's
pub const CUSTOM_ZONE_ID: &str = "tzone://Microsoft/Custom";
pub const CUSTOM_ZONE_NAME: &str = "Customized Time Zone";

/// A stored working hours zone name that is not a zone of the server (or is empty): the zone is the customized one. (Exchange
/// also treats a known name whose stored rules differ from the server's as custom; not checked here, as the rules of the
/// zones the clients write may differ in details from exmail's tables.)
pub fn is_custom_zone(name: &str) -> bool {
    name.is_empty() || name.eq_ignore_ascii_case(CUSTOM_ZONE_ID) || !crate::regional::valid_time_zone(name)
}

/// The display name of a Windows zone in OWA's list (the id when it is not in the list).
pub(crate) fn zone_display_name(id: &str) -> String {
    crate::actions::time_zones().into_iter().find(|(_, k)| k == id).map_or_else(|| id.to_owned(), |(n, _)| n)
}

/// Minutes after midnight in `from` as minutes after the same midnight in `to`, on the day of `now`.
pub(crate) fn convert_minutes(minutes: u16, from: &str, to: &str, now: chrono::DateTime<chrono::Utc>) -> i64 {
    let (Some(f), Some(t)) = (ex_cal::Zone::resolve(from), ex_cal::Zone::resolve(to)) else { return i64::from(minutes) };
    let day = now.date_naive().and_hms_opt(0, 0, 0).unwrap_or_default();
    let local = day + chrono::Duration::minutes(i64::from(minutes));
    let shown = t.to_local(f.local_to_utc(local));
    (shown - day).num_minutes()
}

/// The UTC offset in minutes (east positive) that a stored `WorkHoursVersion1/TimeZone` has at `now`: its bias and, between its
/// daylight saving and standard transitions (`SYSTEMTIME` rules: month, week of the month, weekday, time), the daylight bias.
pub fn stored_zone_offset(z: &WorkHoursZone, now: chrono::DateTime<chrono::Utc>) -> i64 {
    use chrono::{Datelike, NaiveDate};
    // `yy/MM/dd` with the week of the month in `dd`; `None` when the zone has no such transition.
    let transition = |t: &ZoneTransition, year: i32| -> Option<chrono::NaiveDateTime> {
        let mut d = t.date.split('/').skip(1);
        let (month, week): (u32, u32) = (d.next()?.parse().ok()?, d.next()?.parse().ok()?);
        if month == 0 || month > 12 || week == 0 || week > 5 {
            return None;
        }
        let first = NaiveDate::from_ymd_opt(year, month, 1)?;
        let dow = u32::try_from(t.day_of_week).ok().filter(|d| *d < 7)?;
        let shift = (dow + 7 - first.weekday().num_days_from_sunday()) % 7;
        let mut day = 1 + shift + 7 * (week - 1);
        let last = NaiveDate::from_ymd_opt(if month == 12 { year + 1 } else { year }, if month == 12 { 1 } else { month + 1 }, 1)?.pred_opt()?.day();
        while day > last {
            day -= 7;
        }
        let mut time = t.time.split(':').map(|p| p.parse::<u32>().ok());
        let (h, m, s) = (time.next()??, time.next()??, time.next().flatten().unwrap_or(0));
        NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(h, m, s)
    };
    let year = now.year();
    let std_total = i64::from(z.bias + z.standard.bias);
    let dst_total = i64::from(z.bias + z.daylight.bias);
    let dst = match (transition(&z.daylight, year), transition(&z.standard, year)) {
        (Some(start), Some(end)) => {
            // The transitions are wall clock times: the daylight start in standard time, the standard start in daylight time.
            let (s, e) = (start + chrono::Duration::minutes(std_total), end + chrono::Duration::minutes(dst_total));
            let n = now.naive_utc();
            if s < e { n >= s && n < e } else { n >= s || n < e }
        }
        _ => false,
    };
    -(if dst { dst_total } else { std_total })
}

/// Like [`convert_minutes`] for working hours saved in a zone the server does not have: the stored rules decide.
fn convert_minutes_stored(minutes: u16, from: &WorkHoursZone, to: &str, now: chrono::DateTime<chrono::Utc>) -> i64 {
    let Some(t) = ex_cal::Zone::resolve(to) else { return i64::from(minutes) };
    let day = now.date_naive().and_hms_opt(0, 0, 0).unwrap_or_default();
    let local = day + chrono::Duration::minutes(i64::from(minutes));
    let utc = local - chrono::Duration::minutes(stored_zone_offset(from, now));
    (t.to_local(utc.and_utc()) - day).num_minutes()
}

/// `UserOptionsType.WorkingHours` (`WorkingHoursType.Load` in the mailbox's time zone): the stored working hours, their times
/// moved into `display_zone` when they were saved in another zone; the defaults when there are none or they are invalid.
pub(crate) fn boot_working_hours(w: &WorkingHours, display_zone: &str) -> Value {
    let valid = w.start_minutes <= 1439 && (1..=1440).contains(&w.end_minutes);
    if w.is_default || !valid {
        return json!({"WorkDays": DEFAULT_WORK_DAYS, "WorkHoursEndTimeInMinutes": DEFAULT_WORK_END, "WorkHoursStartTimeInMinutes": DEFAULT_WORK_START});
    }
    let (mut start, mut end) = (i64::from(w.start_minutes), i64::from(w.end_minutes));
    if is_custom_zone(&w.time_zone.name) {
        // Lab: a WorkHours message of an unknown zone is converted with its stored bias and rules.
        let now = chrono::Utc::now();
        start = convert_minutes_stored(w.start_minutes, &w.time_zone, display_zone, now);
        end = convert_minutes_stored(w.end_minutes, &w.time_zone, display_zone, now);
    } else if !w.time_zone.name.eq_ignore_ascii_case(display_zone) {
        let now = chrono::Utc::now();
        start = convert_minutes(w.start_minutes, &w.time_zone.name, display_zone, now);
        end = convert_minutes(w.end_minutes, &w.time_zone.name, display_zone, now);
    }
    json!({"WorkDays": w.days, "WorkHoursEndTimeInMinutes": end, "WorkHoursStartTimeInMinutes": start})
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn entries_are_read_as_their_type_only() {
        let e = |t: &str, v: &str| json!({"type": t, "values": [v]});
        assert_eq!(typed(Kind::Bool, "alwaysshowbcc", &e("Boolean", "True")), Some(json!(true)));
        assert_eq!(typed(Kind::Bool, "alwaysshowbcc", &e("String", "true")), None);
        assert_eq!(typed(Kind::Int, "composefontsize", &e("Integer32", "4")), Some(json!(4)));
        assert_eq!(typed(Kind::Int, "composefontsize", &e("Integer32", "x")), None);
        assert_eq!(typed(Kind::Str, "composefontname", &e("String", "Arial")), Some(json!("Arial")));
        // The one string form Exchange repairs.
        assert_eq!(typed(Kind::Int, "ConversationSortOrder", &e("String", "chronologicalnewestonbottom")), Some(json!(9)));
        assert_eq!(typed(Kind::Int, "readreceipt", &e("String", "AlwaysSend")), None);
        assert_eq!(stored_form(Kind::Int, &json!(3)), Some(("Integer32", "3".to_owned())));
        assert_eq!(stored_form(Kind::Int, &json!(1u64 << 40)), None);
        assert_eq!(stored_form(Kind::Bool, &json!("true")), None);
    }

    #[test]
    fn zones_are_written_as_systemtime_rules() {
        // Lab (Set-MailboxCalendarConfiguration without a zone on a mailbox without working hours).
        let z = work_hours_zone("Pacific Standard Time");
        assert_eq!((z.bias, z.standard.bias, z.daylight.bias), (480, 0, -60));
        assert_eq!((z.standard.time.as_str(), z.standard.date.as_str()), ("02:00:00", "00/11/01"));
        assert_eq!((z.daylight.time.as_str(), z.daylight.date.as_str()), ("02:00:00", "00/03/02"));
        // Lab: a zone without daylight saving time.
        let t = work_hours_zone("Tokyo Standard Time");
        assert_eq!((t.bias, t.standard.bias, t.daylight.bias, t.standard.date.as_str(), t.daylight.time.as_str()), (-540, 0, 0, "00/00/00", "00:00:00"));
    }

    #[test]
    fn boot_working_hours_are_shown_in_the_mailbox_zone() {
        // Lab: Tokyo 10:00-18:00 shows as 60-540 for a mailbox in UTC.
        let w = WorkingHours { days: 42, start_minutes: 600, end_minutes: 1080, time_zone: work_hours_zone("Tokyo Standard Time"), is_default: false };
        assert_eq!(boot_working_hours(&w, "UTC"), json!({"WorkDays": 42, "WorkHoursEndTimeInMinutes": 540, "WorkHoursStartTimeInMinutes": 60}));
        assert_eq!(boot_working_hours(&w, "Tokyo Standard Time")["WorkHoursStartTimeInMinutes"], 600);
        assert_eq!(boot_working_hours(&WorkingHours::default(), "UTC")["WorkHoursStartTimeInMinutes"], 480);
        let now = chrono::Utc.with_ymd_and_hms(2026, 7, 1, 12, 0, 0).unwrap();
        // A zone the server does not have: its stored rules (Berlin's, from the lab's custom zone capture) are used.
        let mut custom = work_hours_zone("W. Europe Standard Time");
        custom.name = "Bogus Zone Xyz".into();
        let (winter, summer) = (chrono::Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap(), chrono::Utc.with_ymd_and_hms(2026, 7, 1, 12, 0, 0).unwrap());
        assert_eq!((stored_zone_offset(&custom, winter), stored_zone_offset(&custom, summer)), (60, 120));
        assert_eq!((convert_minutes_stored(540, &custom, "UTC", winter), convert_minutes_stored(540, &custom, "UTC", summer)), (480, 420));
        assert!(is_custom_zone("Bogus Zone Xyz") && is_custom_zone("") && !is_custom_zone("W. Europe Standard Time"));
        // 9:00 in Berlin (summer) is 7:00 UTC.
        assert_eq!(convert_minutes(540, "W. Europe Standard Time", "UTC", now), 420);
    }
}
