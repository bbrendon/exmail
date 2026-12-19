//! `DeleteCalendarEvent`, `CancelCalendarEvent`, `RespondToCalendarEvent` and `UpdateCalendarEvent` (`calevents.rs`), with
//! requests as the OWA calendar surface sends them.

use super::*;

fn hdr() -> Value {
    json!({"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013"})
}

fn at(h: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::hours(h)).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Creates an appointment (`CreateItem`) and answers its id; `attendees` makes it a meeting that is sent.
async fn create(e: &Env, cookies: &str, canary: &str, subject: &str, attendees: &[&str]) -> String {
    let mut item = json!({"__type": "CalendarItem:#Exchange", "Subject": subject, "Start": at(30), "End": at(31)});
    if !attendees.is_empty() {
        item["RequiredAttendees"] = json!(attendees.iter().map(|a| json!({"__type": "AttendeeType:#Exchange", "Mailbox": {"EmailAddress": a, "RoutingType": "SMTP"}})).collect::<Vec<_>>());
    }
    let disp = if attendees.is_empty() { "SendToNone" } else { "SendToAllAndSaveCopy" };
    let r = service(e, cookies, canary, "CreateItem", &json!({"Header": hdr(), "Body": {"MessageDisposition": "SaveOnly", "SendMeetingInvitations": disp, "Items": [item]}})).await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    m["Items"][0]["ItemId"]["Id"].as_str().unwrap().to_owned()
}

/// Subjects in a folder (`FindItem`).
async fn subjects(e: &Env, cookies: &str, canary: &str, folder: &str) -> Vec<String> {
    let r = service(e, cookies, canary, "FindItem", &json!({"Header": hdr(), "Body": {"ItemShape": {"BaseShape": "Default"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": folder}]}})).await;
    let items = r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"].as_array().cloned().unwrap_or_default();
    items.iter().filter_map(|i| i["Subject"].as_str().map(str::to_owned)).collect()
}

fn event_req(body: Value) -> Value {
    json!({"Header": hdr(), "Body": body})
}

fn id(id: &str) -> Value {
    json!({"__type": "ItemId:#Exchange", "Id": id})
}

#[tokio::test]
async fn delete_calendar_event_moves_an_own_appointment_to_deleted_items() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let ev = create(&e, &alice, &canary, "Lunch", &[]).await;
    let r = service(&e, &alice, &canary, "DeleteCalendarEvent", &event_req(json!({"__type": "DeleteCalendarEventRequest:#Exchange", "EventId": id(&ev)}))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!((r.json()["Body"]["ResponseCode"].clone(), r.json()["Body"]["ResponseClass"].clone()), (json!("NoError"), json!("Success")), "{}", r.body);
    assert_eq!(r.json()["Header"]["ServerVersionInfo"]["MajorVersion"], 15);
    assert!(!subjects(&e, &alice, &canary, "calendar").await.contains(&"Lunch".to_owned()));
    assert!(subjects(&e, &alice, &canary, "deleteditems").await.contains(&"Lunch".to_owned()));
    // The event is gone from the calendar: an error message, not a fault.
    let r = service(&e, &alice, &canary, "DeleteCalendarEvent", &event_req(json!({"EventId": id("AAAA")}))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["Body"]["ResponseClass"], "Error", "{}", r.body);
    // No event id: `ErrorInvalidIdMalformedException`.
    let r = service(&e, &alice, &canary, "DeleteCalendarEvent", &event_req(json!({}))).await;
    assert_eq!((r.json()["Body"]["ResponseCode"].clone(), r.json()["Body"]["ResponseClass"].clone()), (json!("ErrorInvalidIdMalformed"), json!("Error")), "{}", r.body);
}

#[tokio::test]
async fn update_calendar_event_applies_the_item_change() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, canary) = get_canary(&e, &alice).await;
    let ev = create(&e, &alice, &canary, "Standup", &[]).await;
    let change = json!({"__type": "ItemChange:#Exchange", "Updates": [
        {"__type": "SetItemField:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "Subject"}, "Item": {"__type": "CalendarItem:#Exchange", "Subject": "Daily sync"}},
        {"__type": "SetItemField:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "Location"}, "Item": {"__type": "CalendarItem:#Exchange", "Location": {"__type": "EnhancedLocationType:#Exchange", "DisplayName": "Room 4"}}}]});
    let r = service(&e, &alice, &canary, "UpdateCalendarEvent", &event_req(json!({"__type": "UpdateCalendarEventRequest:#Exchange", "EventId": id(&ev), "ItemChange": change, "UpdateAsCoOrganizer": false}))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    assert!(m["Items"][0]["ItemId"]["Id"].is_string(), "{}", r.body);
    assert!(subjects(&e, &alice, &canary, "calendar").await.contains(&"Daily sync".to_owned()));
    // No `ItemChange` is an invalid request.
    let r = service(&e, &alice, &canary, "UpdateCalendarEvent", &event_req(json!({"EventId": id(&ev)}))).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
}

#[tokio::test]
async fn meeting_events_are_cancelled_by_the_organizer_and_answered_by_attendees() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    let ev = create(&e, &alice, &a_canary, "Review", &["bob@example.test"]).await;
    // The organizer cannot respond to the own meeting (`RespondToEventBase.Validate`).
    let respond = |id_: &str, kind: &str, send: bool| event_req(json!({"__type": "RespondToCalendarEventRequest:#Exchange", "EventId": id(id_), "Response": kind, "SendResponse": send}));
    let r = service(&e, &alice, &a_canary, "RespondToCalendarEvent", &respond(&ev, "Accept", true)).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
    // Bob's copy: an unknown response type is invalid; answering without a response succeeds and keeps the event.
    let r = service(&e, &bob, &b_canary, "FindItem", &json!({"Header": hdr(), "Body": {"ItemShape": {"BaseShape": "IdOnly"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}]}})).await;
    let bob_ev = r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"][0]["ItemId"]["Id"].as_str().expect(&r.body).to_owned();
    let r = service(&e, &bob, &b_canary, "RespondToCalendarEvent", &respond(&bob_ev, "Unknown", true)).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
    let r = service(&e, &bob, &b_canary, "RespondToCalendarEvent", &respond(&bob_ev, "Tentative", false)).await;
    assert_eq!(r.json()["Body"]["ResponseClass"], "Success", "{}", r.body);
    assert!(subjects(&e, &bob, &b_canary, "calendar").await.contains(&"Review".to_owned()));
    assert!(subjects(&e, &bob, &b_canary, "drafts").await.is_empty(), "a response that is not sent leaves no draft");
    // Declining takes the event off the calendar.
    let r = service(&e, &bob, &b_canary, "RespondToCalendarEvent", &respond(&bob_ev, "Decline", true)).await;
    assert_eq!(r.json()["Body"]["ResponseClass"], "Success", "{}", r.body);
    assert!(!subjects(&e, &bob, &b_canary, "calendar").await.contains(&"Review".to_owned()));
    // The organizer cancels with notes; the event leaves the calendar.
    let r = service(&e, &alice, &a_canary, "CancelCalendarEvent", &event_req(json!({"__type": "CancelCalendarEventRequest:#Exchange", "EventId": id(&ev),
        "Notes": {"__type": "BodyContentType:#Exchange", "BodyType": "Text", "Value": "called off"}}))).await;
    assert_eq!(r.json()["Body"]["ResponseClass"], "Success", "{}", r.body);
    assert!(!subjects(&e, &alice, &a_canary, "calendar").await.contains(&"Review".to_owned()));
}

/// `ForwardCalendarEvent` sends a message "FW: subject" with the notes to the forwardees; `RefreshCalendarEvent` is a no-op that
/// succeeds for an event that exists.
#[tokio::test]
async fn forward_calendar_event_sends_the_event_to_the_forwardees() {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let ev = create(&e, &cookies, &canary, "Planning", &[]).await;
    let r = service(&e, &cookies, &canary, "RefreshCalendarEvent", &event_req(json!({"EventId": id(&ev)}))).await.json();
    assert_eq!(r["Body"]["ResponseCode"], "NoError", "{r}");
    let fwd = json!({"EventId": id(&ev), "Importance": "High", "Notes": {"BodyType": "Text", "Value": "FYI"},
        "Forwardees": [{"Name": "Bob", "EmailAddress": "bob@example.test", "RoutingType": "SMTP"}]});
    let r = service(&e, &cookies, &canary, "ForwardCalendarEvent", &event_req(fwd)).await.json();
    assert_eq!(r["Body"]["ResponseCode"], "NoError", "{r}");
    assert!(subjects(&e, &cookies, &canary, "sentitems").await.contains(&"FW: Planning".to_owned()));
}

/// Bob's calendar item of the meeting: its EWS id and its store id.
async fn bob_event(e: &Env, bob: &str, b_canary: &str) -> (String, i64) {
    let r = service(e, bob, b_canary, "FindItem", &json!({"Header": hdr(), "Body": {"ItemShape": {"BaseShape": "IdOnly"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}]}})).await;
    let id_ = r.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"][0]["ItemId"]["Id"].as_str().expect(&r.body).to_owned();
    let acct = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let store_id = ex_ews::EwsIds::new(&acct).item_store_id(&id_).unwrap();
    (id_, store_id)
}

/// `ForwardCalendarEvent` of a meeting forwards the meeting request ("FW: subject" at the forwardee, the event in the
/// forwardee's calendar) and tells the organizer with a `MeetingForwardNotification` when an attendee forwards; the organizer's own
/// forward sends no notification.
#[tokio::test]
async fn forwarding_a_meeting_sends_the_request_and_notifies_the_organizer() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    let carol = logon(&e, "carol@example.test", "secret", "4").await;
    let (carol, c_canary) = get_canary(&e, &carol).await;
    let ev = create(&e, &alice, &a_canary, "Review", &["bob@example.test"]).await;
    let (bob_ev, _) = bob_event(&e, &bob, &b_canary).await;
    let fwd = |id_: &str| json!({"EventId": id(id_), "Notes": {"BodyType": "Text", "Value": "Please join"},
        "Forwardees": [{"Name": "Carol", "EmailAddress": "carol@example.test", "RoutingType": "SMTP"}]});
    let r = service(&e, &bob, &b_canary, "ForwardCalendarEvent", &event_req(fwd(&bob_ev))).await.json();
    assert_eq!(r["Body"]["ResponseCode"], "NoError", "{r}");
    assert!(subjects(&e, &carol, &c_canary, "inbox").await.contains(&"FW: Review".to_owned()));
    assert!(subjects(&e, &carol, &c_canary, "calendar").await.contains(&"Review".to_owned()), "the forwardee has the meeting");
    assert!(subjects(&e, &bob, &b_canary, "sentitems").await.contains(&"FW: Review".to_owned()));
    let told = subjects(&e, &alice, &a_canary, "inbox").await;
    assert!(told.contains(&"Meeting Forward Notification: Review".to_owned()), "{told:?}");
    // The organizer forwards: no notification, the forwardee gets the request again (the attendant removes the superseded one).
    let r = service(&e, &alice, &a_canary, "ForwardCalendarEvent", &event_req(fwd(&ev))).await.json();
    assert_eq!(r["Body"]["ResponseCode"], "NoError", "{r}");
    assert!(subjects(&e, &carol, &c_canary, "inbox").await.contains(&"FW: Review".to_owned()));
    assert_eq!(subjects(&e, &alice, &a_canary, "inbox").await.iter().filter(|s| s.starts_with("Meeting Forward Notification")).count(), 1);
}

/// A meeting marked "do not forward" cannot be forwarded by an attendee.
#[tokio::test]
async fn do_not_forward_meeting_cannot_be_forwarded_by_an_attendee() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    let carol = logon(&e, "carol@example.test", "secret", "4").await;
    let (carol, c_canary) = get_canary(&e, &carol).await;
    create(&e, &alice, &a_canary, "Secret", &["bob@example.test"]).await;
    let (bob_ev, store_id) = bob_event(&e, &bob, &b_canary).await;
    // The flag on Bob's copy, as the store holds it.
    let acct = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let item = e.state.store.item(acct.id, store_id).await.unwrap();
    let mut c = ex_pim::CalendarItem::from_props(&item.props);
    c.extra.insert("do_not_forward".into(), json!(true));
    e.state.store.update_props(acct.id, item.id, &item.subject, &c.to_props()).await.unwrap();
    let fwd = json!({"EventId": id(&bob_ev), "Forwardees": [{"Name": "Carol", "EmailAddress": "carol@example.test", "RoutingType": "SMTP"}]});
    let r = service(&e, &bob, &b_canary, "ForwardCalendarEvent", &event_req(fwd)).await.json();
    assert_eq!(r["Body"]["ResponseCode"], "ErrorCalendarForwardActionNotAllowed", "{r}");
    assert!(!subjects(&e, &carol, &c_canary, "inbox").await.contains(&"FW: Secret".to_owned()));
}

/// `RespondToMeetingMessage` answers the request message in the inbox: the correlated event is answered, the message is read and
/// moves to Deleted Items.
#[tokio::test]
async fn meeting_request_messages_are_answered_and_moved_to_deleted_items() {
    let e = env().await;
    let alice = logon(&e, "alice@example.test", "secret", "4").await;
    let (alice, a_canary) = get_canary(&e, &alice).await;
    let bob = logon(&e, "bob@example.test", "secret", "4").await;
    let (bob, b_canary) = get_canary(&e, &bob).await;
    create(&e, &alice, &a_canary, "Retro", &["bob@example.test"]).await;
    let list = service(&e, &bob, &b_canary, "FindItem", &json!({"Header": hdr(), "Body": {"ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "ItemClass"}]},
        "Traversal": "Shallow", "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}]}})).await;
    let items = list.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"].as_array().cloned().unwrap_or_default();
    let request = items.iter().find(|i| i["ItemClass"].as_str().is_some_and(|c| c.starts_with("IPM.Schedule.Meeting.Request"))).unwrap_or_else(|| panic!("{}", list.body));
    let msg = request["ItemId"]["Id"].as_str().unwrap().to_owned();
    let respond = |kind: &str, send: bool, message: Value| event_req(json!({"__type": "RespondToMeetingMessageRequest:#Exchange", "MeetingMessageId": message, "Response": kind, "SendResponse": send}));
    // No id, an unknown response type and an item that is no meeting request are refused.
    let r = service(&e, &bob, &b_canary, "RespondToMeetingMessage", &event_req(json!({"Response": "Accept", "SendResponse": false}))).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidIdMalformed", "{}", r.body);
    let r = service(&e, &bob, &b_canary, "RespondToMeetingMessage", &respond("Unknown", false, id(&msg))).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
    let cal = service(&e, &bob, &b_canary, "FindItem", &json!({"Header": hdr(), "Body": {"ItemShape": {"BaseShape": "IdOnly"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}]}})).await;
    let bob_ev = cal.json()["Body"]["ResponseMessages"]["Items"][0]["RootFolder"]["Items"][0]["ItemId"]["Id"].as_str().expect(&cal.body).to_owned();
    let r = service(&e, &bob, &b_canary, "RespondToMeetingMessage", &respond("Accept", false, id(&bob_ev))).await;
    assert_eq!(r.json()["Body"]["ResponseCode"], "ErrorInvalidRequest", "{}", r.body);
    // Accepting with a response: the message leaves the inbox for Deleted Items and the event stays on the calendar.
    let r = service(&e, &bob, &b_canary, "RespondToMeetingMessage", &respond("Accept", true, id(&msg))).await;
    assert_eq!(r.json()["Body"]["ResponseClass"], "Success", "{}", r.body);
    assert!(!subjects(&e, &bob, &b_canary, "inbox").await.contains(&"Retro".to_owned()));
    assert!(subjects(&e, &bob, &b_canary, "deleteditems").await.contains(&"Retro".to_owned()));
    assert!(subjects(&e, &bob, &b_canary, "calendar").await.contains(&"Retro".to_owned()));
    assert!(subjects(&e, &alice, &a_canary, "inbox").await.iter().any(|s| s.starts_with("Accepted: Retro")));
}
