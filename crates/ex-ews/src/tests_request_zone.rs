//! The date-time properties of an answer are written in the time zone of the request's `TimeZoneContext`.

use crate::tests::{env, send, Env};
use base64::Engine;
use chrono::{TimeZone, Utc};
use ex_store::{Flags, FolderRole};

const NS: &str = r#"xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types""#;

fn msg(date: &str) -> Vec<u8> {
    format!("From: carol@remote.test\r\nTo: alice@example.test\r\nSubject: zoned\r\nDate: {date}\r\nMessage-ID: <z@remote.test>\r\n\r\nbody\r\n").into_bytes()
}

/// A SOAP request of `version` with a `TimeZoneContext` naming `zone` (none for `None`).
async fn soap(e: &Env, version: &str, zone: Option<&str>, body: &str) -> String {
    let tz = zone.map(|z| format!(r#"<t:TimeZoneContext><t:TimeZoneDefinition Id="{z}"/></t:TimeZoneContext>"#)).unwrap_or_default();
    let env = format!(r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope {NS}><s:Header><t:RequestServerVersion Version="{version}"/>{tz}</s:Header><s:Body>{body}</s:Body></s:Envelope>"#);
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("alice@example.test:secret"));
    let (st, _, text) = send(e, "POST", "/EWS/Exchange.asmx", Some(auth), env).await;
    assert_eq!(st, axum::http::StatusCode::OK, "{text}");
    text
}

fn get_item(id: &str) -> String {
    format!(
        r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:DateTimeReceived"/><t:FieldURI FieldURI="item:DateTimeSent"/><t:FieldURI FieldURI="item:DateTimeCreated"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
    )
}

/// A message received at `received` (and sent then), its EWS id.
async fn delivered(e: &Env, received: chrono::DateTime<Utc>, date_header: &str) -> String {
    let store = &e.state.store;
    let a = store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = store.folder_by_role(a.id, FolderRole::Inbox).await.unwrap();
    let item = store.append_message(a.id, inbox.id, &msg(date_header), Flags(0), &[], Some(received)).await.unwrap();
    crate::ids::encode_item(&crate::ids::IdCtx { guid: ex_core::ids::mailbox_guid("alice@example.test"), address: "alice@example.test".into(), smtp_based: false }, item.id)
}

#[tokio::test]
async fn item_times_are_in_the_request_time_zone() {
    let e = env().await;
    let id = delivered(&e, Utc.with_ymd_and_hms(2026, 12, 13, 20, 51, 4).unwrap(), "Sun, 13 Dec 2026 12:51:04 -0800").await;
    let text = soap(&e, "Exchange2013_SP1", Some("Pacific Standard Time"), &get_item(&id)).await;
    for el in ["DateTimeReceived", "DateTimeSent", "DateTimeCreated"] {
        assert!(text.contains(&format!("<t:{el}>2026-12-13T12:51:04-08:00</t:{el}>")), "{el}: {text}");
    }
    // FindItem rows too.
    let find = r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:DateTimeReceived"/></t:AdditionalProperties></m:ItemShape><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>"#;
    let text = soap(&e, "Exchange2013_SP1", Some("Pacific Standard Time"), find).await;
    assert!(text.contains("<t:DateTimeReceived>2026-12-13T12:51:04-08:00</t:DateTimeReceived>"), "{text}");
    // A zone east of UTC with a half-hour offset.
    let text = soap(&e, "Exchange2016", Some("India Standard Time"), &get_item(&id)).await;
    assert!(text.contains("<t:DateTimeReceived>2026-12-14T02:21:04+05:30</t:DateTimeReceived>"), "{text}");
}

#[tokio::test]
async fn daylight_saving_time_has_its_own_offset() {
    let e = env().await;
    let id = delivered(&e, Utc.with_ymd_and_hms(2026, 7, 1, 20, 51, 4).unwrap(), "Wed, 1 Jul 2026 13:51:04 -0700").await;
    let text = soap(&e, "Exchange2013_SP1", Some("Pacific Standard Time"), &get_item(&id)).await;
    assert!(text.contains("<t:DateTimeReceived>2026-07-01T13:51:04-07:00</t:DateTimeReceived>"), "{text}");
}

#[tokio::test]
async fn utc_without_a_time_zone_context_or_before_exchange2010() {
    let e = env().await;
    let id = delivered(&e, Utc.with_ymd_and_hms(2026, 12, 13, 20, 51, 4).unwrap(), "Sun, 13 Dec 2026 12:51:04 -0800").await;
    let text = soap(&e, "Exchange2013_SP1", None, &get_item(&id)).await;
    assert!(text.contains("<t:DateTimeReceived>2026-12-13T20:51:04Z</t:DateTimeReceived>"), "{text}");
    // An Exchange2007_SP1 request is answered in UTC whatever its TimeZoneContext says.
    let text = soap(&e, "Exchange2007_SP1", Some("Pacific Standard Time"), &get_item(&id)).await;
    assert!(text.contains("<t:DateTimeReceived>2026-12-13T20:51:04Z</t:DateTimeReceived>"), "{text}");
    // A zone whose offset is zero at that time is written with `Z` (ToOffsetXsdDateTime: bias 0).
    let text = soap(&e, "Exchange2013_SP1", Some("GMT Standard Time"), &get_item(&id)).await;
    assert!(text.contains("<t:DateTimeReceived>2026-12-13T20:51:04Z</t:DateTimeReceived>"), "{text}");
}

/// Input with an offset is the instant it names; the answer writes it back in the request's zone. The iCalendar `DateTimeStamp`
/// stays UTC (`ICalendar.DateTimeStampProperty`: `ToUtcXsdDateTime`).
#[tokio::test]
async fn calendar_times_with_an_offset_round_trip() {
    let e = env().await;
    let create = r#"<m:CreateItem SendMeetingInvitations="SendToNone"><m:Items><t:CalendarItem><t:Subject>zoned</t:Subject><t:Start>2027-01-05T10:00:00-08:00</t:Start><t:End>2027-01-05T11:00:00-08:00</t:End></t:CalendarItem></m:Items></m:CreateItem>"#;
    let text = soap(&e, "Exchange2013_SP1", Some("Pacific Standard Time"), create).await;
    let id = text.split("<t:ItemId Id=\"").nth(1).and_then(|r| r.split('"').next()).expect("created").to_owned();
    let get = format!(
        r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="calendar:Start"/><t:FieldURI FieldURI="calendar:End"/><t:FieldURI FieldURI="calendar:DateTimeStamp"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#
    );
    let utc = soap(&e, "Exchange2013_SP1", None, &get).await;
    assert!(utc.contains("<t:Start>2027-01-05T18:00:00Z</t:Start>") && utc.contains("<t:End>2027-01-05T19:00:00Z</t:End>"), "{utc}");
    let pst = soap(&e, "Exchange2013_SP1", Some("Pacific Standard Time"), &get).await;
    assert!(pst.contains("<t:Start>2027-01-05T10:00:00-08:00</t:Start>") && pst.contains("<t:End>2027-01-05T11:00:00-08:00</t:End>"), "{pst}");
    if let Some(stamp) = pst.split("<t:DateTimeStamp>").nth(1).and_then(|r| r.split('<').next()) {
        assert!(stamp.ends_with('Z'), "DateTimeStamp stays UTC: {pst}");
    }
}

fn first_id(text: &str) -> String {
    text.split("<t:ItemId Id=\"").nth(1).and_then(|r| r.split('"').next()).expect("an item id").to_owned()
}

fn elements<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    text.split(&format!("<t:{name}>")).skip(1).filter_map(|r| r.split('<').next()).collect()
}

/// The stored times of an item, read in UTC (no `TimeZoneContext`).
async fn stored(e: &Env, id: &str, fields: &[&str]) -> Vec<String> {
    let uris: String = fields.iter().map(|f| format!(r#"<t:FieldURI FieldURI="{f}"/>"#)).collect();
    let get = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{uris}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let text = soap(e, "Exchange2013_SP1", None, &get).await;
    fields.iter().map(|f| elements(&text, f.split(':').next_back().unwrap()).first().map_or_else(String::new, |v| (*v).to_owned())).collect()
}

async fn create(e: &Env, zone: Option<&str>, item: &str) -> String {
    let req = format!(r#"<m:CreateItem SendMeetingInvitations="SendToNone" MessageDisposition="SaveOnly"><m:Items>{item}</m:Items></m:CreateItem>"#);
    first_id(&soap(e, "Exchange2013_SP1", zone, &req).await)
}

fn update(id: &str, fields: &[(&str, &str)]) -> String {
    let updates: String = fields
        .iter()
        .map(|(f, v)| format!(r#"<t:SetItemField><t:FieldURI FieldURI="calendar:{f}"/><t:CalendarItem><t:{f}>{v}</t:{f}></t:CalendarItem></t:SetItemField>"#))
        .collect();
    format!(r#"<m:UpdateItem ConflictResolution="AlwaysOverwrite" SendMeetingInvitationsOrCancellations="SendToNone"><m:ItemChanges><t:ItemChange><t:ItemId Id="{id}"/><t:Updates>{updates}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>"#)
}

async fn view(e: &Env, from: &str, to: &str) -> Vec<String> {
    let find = format!(r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="calendar:Start"/></t:AdditionalProperties></m:ItemShape><m:CalendarView StartDate="{from}" EndDate="{to}"/><m:ParentFolderIds><t:DistinguishedFolderId Id="calendar"/></m:ParentFolderIds></m:FindItem>"#);
    let text = soap(e, "Exchange2013_SP1", None, &find).await;
    elements(&text, "Start").iter().map(|s| (*s).to_owned()).collect()
}

/// A time without an offset is a wall-clock time of the request's zone when the item is made, and of the item's zone when it
/// is changed; a time with `Z` or an offset is the instant it names (all as the lab stores them).
#[tokio::test]
async fn times_without_an_offset_are_wall_clock_times() {
    let e = env().await;
    for (zone, start, moved) in [("Pacific Standard Time", "2027-01-15T10:00:00Z", "2027-01-16T12:00:00Z"), ("Tokyo Standard Time", "2027-01-14T17:00:00Z", "2027-01-15T19:00:00Z")] {
        let item = "<t:CalendarItem><t:Subject>wall</t:Subject><t:Start>2027-01-15T02:00:00</t:Start><t:End>2027-01-15T03:00:00</t:End></t:CalendarItem>";
        let id = create(&e, Some(zone), item).await;
        assert_eq!(stored(&e, &id, &["calendar:Start"]).await, [start], "{zone}");
        // The item's zone counts, not the one of the request that changes it.
        soap(&e, "Exchange2013_SP1", Some("India Standard Time"), &update(&id, &[("Start", "2027-01-16T04:00:00"), ("End", "2027-01-16T05:00:00")])).await;
        assert_eq!(stored(&e, &id, &["calendar:Start"]).await, [moved], "{zone}");
    }
    let exact = "<t:CalendarItem><t:Subject>exact</t:Subject><t:Start>2027-01-15T02:00:00Z</t:Start><t:End>2027-01-15T08:00:00+05:00</t:End></t:CalendarItem>";
    let id = create(&e, Some("Pacific Standard Time"), exact).await;
    assert_eq!(stored(&e, &id, &["calendar:Start", "calendar:End"]).await, ["2027-01-15T02:00:00Z", "2027-01-15T03:00:00Z"]);
    // A named zone wins over the request's.
    let named = r#"<t:CalendarItem><t:Subject>named</t:Subject><t:Start>2027-01-15T02:00:00</t:Start><t:End>2027-01-15T03:00:00</t:End><t:StartTimeZone Id="Tokyo Standard Time"/></t:CalendarItem>"#;
    let id = create(&e, Some("Pacific Standard Time"), named).await;
    assert_eq!(stored(&e, &id, &["calendar:Start"]).await, ["2027-01-14T17:00:00Z"]);
    let task = "<t:Task><t:Subject>task</t:Subject><t:ReminderDueBy>2027-01-15T08:00:00</t:ReminderDueBy><t:ReminderIsSet>true</t:ReminderIsSet><t:DueDate>2027-01-20T00:00:00</t:DueDate><t:StartDate>2027-01-18T00:00:00</t:StartDate></t:Task>";
    let id = create(&e, Some("Tokyo Standard Time"), task).await;
    assert_eq!(stored(&e, &id, &["task:StartDate", "task:DueDate"]).await, ["2027-01-17T15:00:00Z", "2027-01-19T15:00:00Z"]);
}

/// A daily series keeps its local time over the change to daylight saving time, so the item has the request's zone.
#[tokio::test]
async fn a_series_keeps_its_local_time_over_the_dst_change() {
    let e = env().await;
    let series = "<t:CalendarItem><t:Subject>daily</t:Subject><t:Start>2027-03-12T09:00:00</t:Start><t:End>2027-03-12T09:30:00</t:End><t:Recurrence><t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence><t:NumberedRecurrence><t:StartDate>2027-03-12</t:StartDate><t:NumberOfOccurrences>4</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence></t:CalendarItem>";
    create(&e, Some("Pacific Standard Time"), series).await;
    assert_eq!(view(&e, "2027-03-11T00:00:00Z", "2027-03-20T00:00:00Z").await, ["2027-03-12T17:00:00Z", "2027-03-13T17:00:00Z", "2027-03-14T16:00:00Z", "2027-03-15T16:00:00Z"]);
}

/// An item made with `Z` times takes the request's zone too, is answered with its ids, and a series keeps its local time.
#[tokio::test]
async fn an_item_made_with_exact_times_takes_the_request_zone() {
    let e = env().await;
    let series = "<t:CalendarItem><t:Subject>exact daily</t:Subject><t:Start>2027-03-12T17:00:00Z</t:Start><t:End>2027-03-12T17:30:00Z</t:End><t:Recurrence><t:DailyRecurrence><t:Interval>1</t:Interval></t:DailyRecurrence><t:NumberedRecurrence><t:StartDate>2027-03-12</t:StartDate><t:NumberOfOccurrences>3</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence></t:CalendarItem>";
    let id = create(&e, Some("Pacific Standard Time"), series).await;
    assert_eq!(
        stored(&e, &id, &["calendar:StartTimeZoneId", "calendar:EndTimeZoneId", "calendar:TimeZone"]).await,
        ["Pacific Standard Time", "Pacific Standard Time", "(UTC-08:00) Pacific Time (US &amp; Canada)"]
    );
    assert_eq!(view(&e, "2027-03-11T00:00:00Z", "2027-03-20T00:00:00Z").await, ["2027-03-12T17:00:00Z", "2027-03-13T17:00:00Z", "2027-03-14T16:00:00Z"]);
    // Lab: AllProperties has the zone ids and name, not the definitions.
    let all = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>AllProperties</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
    let text = soap(&e, "Exchange2016", None, &all).await;
    assert!(text.contains("<t:StartTimeZoneId>Pacific Standard Time</t:StartTimeZoneId>") && !text.contains("<t:StartTimeZone "), "{text}");
}

/// The reminder of an appointment is due at its start, whatever the minutes (lab).
#[tokio::test]
async fn reminder_due_by_of_an_appointment_is_its_start() {
    let e = env().await;
    let item = "<t:CalendarItem><t:Subject>due</t:Subject><t:ReminderIsSet>true</t:ReminderIsSet><t:ReminderMinutesBeforeStart>60</t:ReminderMinutesBeforeStart><t:Start>2027-01-15T02:00:00</t:Start><t:End>2027-01-15T03:00:00</t:End></t:CalendarItem>";
    let id = create(&e, Some("Tokyo Standard Time"), item).await;
    assert_eq!(stored(&e, &id, &["item:ReminderDueBy"]).await, ["2027-01-14T17:00:00Z"]);
}

/// A birthday is the date of the given time (without an offset: in the request's zone) at 11:59 UTC.
#[tokio::test]
async fn birthdays_are_dates_at_noon() {
    let e = env().await;
    for (zone, value, stored_as) in [
        ("Pacific Standard Time", "2027-01-15T00:00:00", "2027-01-15T11:59:00Z"),
        ("Pacific Standard Time", "2027-01-15T00:00:00Z", "2027-01-14T11:59:00Z"),
        ("Tokyo Standard Time", "2027-01-15T00:00:00", "2027-01-15T11:59:00Z"),
        ("Tokyo Standard Time", "2027-01-15T18:00:00Z", "2027-01-16T11:59:00Z"),
    ] {
        let item = format!("<t:Contact><t:DisplayName>born</t:DisplayName><t:Birthday>{value}</t:Birthday><t:WeddingAnniversary>{value}</t:WeddingAnniversary></t:Contact>");
        let id = create(&e, Some(zone), &item).await;
        assert_eq!(stored(&e, &id, &["contacts:Birthday", "contacts:WeddingAnniversary"]).await, [stored_as, stored_as], "{zone} {value}");
    }
}

/// Follow-up dates without an offset are wall-clock times of the request's zone (lab).
#[tokio::test]
async fn flag_dates_are_in_the_request_zone() {
    let e = env().await;
    for (zone, start, due) in [("Pacific Standard Time", "2027-01-15T08:00:00Z", "2027-01-20T08:00:00Z"), ("Tokyo Standard Time", "2027-01-14T15:00:00Z", "2027-01-19T15:00:00Z")] {
        let item = "<t:Message><t:Subject>flag</t:Subject><t:Flag><t:FlagStatus>Flagged</t:FlagStatus><t:StartDate>2027-01-15T00:00:00</t:StartDate><t:DueDate>2027-01-20T00:00:00</t:DueDate></t:Flag></t:Message>";
        let id = create(&e, Some(zone), item).await;
        let get = format!(r#"<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Flag"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{id}"/></m:ItemIds></m:GetItem>"#);
        let text = soap(&e, "Exchange2016", None, &get).await;
        assert_eq!((elements(&text, "StartDate"), elements(&text, "DueDate")), (vec![start], vec![due]), "{zone}");
    }
}
