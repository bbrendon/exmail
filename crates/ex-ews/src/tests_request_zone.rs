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
