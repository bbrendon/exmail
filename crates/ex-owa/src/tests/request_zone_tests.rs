//! The EWS-style actions answer the item times in the time zone of the request's `Header.TimeZoneContext`

use super::*;
use chrono::TimeZone;

fn header(zone: Option<&str>) -> Value {
    let mut h = json!({"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"});
    if let Some(z) = zone {
        h["TimeZoneContext"] = json!({"__type": "TimeZoneContext:#Exchange", "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": z}});
    }
    h
}

/// A message for Alice received at 20:51:04Z on 2026-12-13 (12:51:04 in Pacific Standard Time), its item and conversation ids.
async fn delivered(e: &Env) -> (String, String) {
    let st = &e.state.store;
    let a = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = st.folder_by_role(a.id, ex_store::FolderRole::Inbox).await.unwrap();
    let raw = b"From: carol@remote.test\r\nTo: alice@example.test\r\nSubject: zoned\r\nDate: Sun, 13 Dec 2026 12:51:04 -0800\r\nMessage-ID: <z@remote.test>\r\n\r\nbody\r\n";
    let at = chrono::Utc.with_ymd_and_hms(2026, 12, 13, 20, 51, 4).unwrap();
    let it = st.append_message(a.id, inbox.id, raw, ex_store::Flags(0), &[], Some(at)).await.unwrap();
    let ids = ex_ews::EwsIds::new(&a);
    (ids.item_of(&it), ids.conversation(&it.subject))
}

#[tokio::test]
async fn item_times_follow_the_request_time_zone() {
    let e = env().await;
    let (cookies, canary) = get_canary(&e, &logon(&e, "alice@example.test", "secret", "4").await).await;
    let (id, conv) = delivered(&e).await;
    let props = json!([{"__type": "PropertyUri:#Exchange", "FieldURI": "DateTimeReceived"}, {"__type": "PropertyUri:#Exchange", "FieldURI": "DateTimeSent"},
        {"__type": "PropertyUri:#Exchange", "FieldURI": "DateTimeCreated"}]);
    let get = |zone: Option<&str>| json!({"__type": "GetItemJsonRequest:#Exchange", "Header": header(zone), "Body": {"__type": "GetItemRequest:#Exchange",
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "AdditionalProperties": props}, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id}]}});

    // The reading pane (owner's report: 12:51 PM Pacific shown as 8:51 PM).
    let r = service(&e, &cookies, &canary, "GetItem", &get(Some("Pacific Standard Time"))).await;
    let it = r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0].clone();
    for k in ["DateTimeReceived", "DateTimeSent", "DateTimeCreated"] {
        assert_eq!(it[k], "2026-12-13T12:51:04-08:00", "{k}: {}", r.body);
    }
    // Without a TimeZoneContext (and with UTC, as the lab capture) the times are UTC.
    for zone in [None, Some("UTC")] {
        let r = service(&e, &cookies, &canary, "GetItem", &get(zone)).await;
        assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["DateTimeReceived"], "2026-12-13T20:51:04Z", "{}", r.body);
    }

    // The message list.
    let r = service(&e, &cookies, &canary, "FindItem", &json!({"__type": "FindItemJsonRequest:#Exchange", "Header": header(Some("Pacific Standard Time")), "Body": {
        "__type": "FindItemRequest:#Exchange", "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly", "AdditionalProperties": props},
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}], "Traversal": "Shallow"}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"][0]["DateTimeReceived"], "2026-12-13T12:51:04-08:00", "{}", r.body);

    // The conversation reading pane.
    let r = service(&e, &cookies, &canary, "GetConversationItems", &json!({"Header": header(Some("Pacific Standard Time")), "Body": {"ItemShape": {"BaseShape": "IdOnly",
        "AdditionalProperties": props}, "SortOrder": "DateOrderAscending", "MaxItemsToReturn": 20,
        "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": conv}}]}})).await;
    let m = r.json()["Body"]["ResponseMessages"]["Items"][0].clone();
    assert_eq!(m["Conversation"]["ConversationNodes"][0]["Items"][0]["DateTimeReceived"], "2026-12-13T12:51:04-08:00", "{}", r.body);

    // The conversation list.
    let r = service(&e, &cookies, &canary, "FindConversation", &json!({"Header": header(Some("Pacific Standard Time")), "Body": {"ConversationShape": {"BaseShape": "Default"},
        "ParentFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}}}})).await;
    assert_eq!(r.json()["Body"]["Conversations"][0]["LastDeliveryTime"], "2026-12-13T12:51:04-08:00", "{}", r.body);
}

/// `TimeZoneDefinitionType.ExTimeZone` throws `TimeZoneException` for an id that names no zone.
#[tokio::test]
async fn unknown_request_time_zone_is_a_fault() {
    let e = env().await;
    let (cookies, canary) = get_canary(&e, &logon(&e, "alice@example.test", "secret", "4").await).await;
    let r = service(&e, &cookies, &canary, "FindItem", &json!({"Header": header(Some("Bogus Zone")), "Body": {"ItemShape": {"BaseShape": "IdOnly"},
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}], "Traversal": "Shallow"}})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    assert_eq!(r.json()["Body"]["ExceptionName"], "TimeZoneException", "{}", r.body);
}

/// The rows `sessiondata.ashx` prefetches for the first paint are in the mailbox's time zone, like the ones the client asks for
/// later. In UTC, mail of a Pacific
/// evening lands under "Tomorrow" and the client's list regroups itself without end (owner's report: /owa/ flickers after sign-in).
#[tokio::test]
async fn session_data_rows_are_in_the_mailbox_time_zone() {
    let e = env().await;
    let (cookies, _) = get_canary(&e, &logon(&e, "alice@example.test", "secret", "4").await).await;
    let a = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let inbox = e.state.store.folder_by_role(a.id, ex_store::FolderRole::Inbox).await.unwrap();
    let raw = b"From: carol@remote.test\r\nTo: alice@example.test\r\nSubject: evening\r\nDate: Tue, 15 Dec 2026 18:44:09 -0800\r\nMessage-ID: <ev@remote.test>\r\n\r\nbody\r\n";
    // Tuesday evening in Pacific Standard Time, Wednesday in UTC.
    let at = chrono::Utc.with_ymd_and_hms(2026, 12, 16, 2, 44, 9).unwrap();
    e.state.store.append_message(a.id, inbox.id, raw, ex_store::Flags(0), &[], Some(at)).await.unwrap();
    for (zone, want) in [("Pacific Standard Time", "2026-12-15T18:44:09-08:00"), ("Tokyo Standard Time", "2026-12-16T11:44:09+09:00"), ("UTC", "2026-12-16T02:44:09Z")] {
        crate::regional::save(&e.state, &a, "en-US", zone, false).await.unwrap();
        let r = send(&e, "POST", "/owa/sessiondata.ashx?appcacheclient=0", &[("cookie", &cookies)], "").await;
        let sd = r.json();
        assert_eq!(sd["owaUserConfig"]["UserOptions"]["TimeZone"], zone);
        let row = &sd["findConversation"]["Body"]["Conversations"][0];
        for k in ["LastDeliveryTime", "LastDeliveryOrRenewTime"] {
            assert_eq!(row[k], want, "{zone} {k}: {row}");
        }
    }
}
