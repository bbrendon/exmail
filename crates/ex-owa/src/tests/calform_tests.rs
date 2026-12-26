//! The calendar form and the meeting messages of the reading pane, with the requests the OWA client sends (recorded in a
//! browser against exmail; the lab takes the same ones): a series is made, opened and edited, a meeting request is shown,
//! answered with a proposed time and the answer shown to the organizer.

use super::*;

struct User {
    cookies: String,
    canary: String,
}

async fn user(e: &Env, name: &str) -> User {
    let c = logon(e, &format!("{name}@example.test"), "secret", "4").await;
    let (cookies, canary) = get_canary(e, &c).await;
    User { cookies, canary }
}

fn request(body: Value) -> Value {
    json!({"Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "V2017_08_18",
        "TimeZoneContext": {"__type": "TimeZoneContext:#Exchange", "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": "UTC"}}}, "Body": body})
}

async fn call(e: &Env, u: &User, action: &str, body: Value) -> Value {
    let r = service(e, &u.cookies, &u.canary, action, &request(body)).await;
    assert_eq!(r.status, StatusCode::OK, "{action}: {}", r.body);
    let body = r.json()["Body"].clone();
    let first = body["ResponseMessages"]["Items"][0].clone();
    let m = if first.is_null() { body } else { first };
    assert_eq!(m["ResponseCode"], "NoError", "{action}: {m}");
    m
}

fn location(name: &str) -> Value {
    json!({"__type": "EnhancedLocation:#Exchange", "Annotation": "", "DisplayName": name,
        "PostalAddress": {"__type": "PersonaPostalAddress:#Exchange", "Type": "Business", "LocationSource": "None"}})
}

fn event(subject: &str, extra: Value) -> Value {
    let mut ev = json!({"__type": "CalendarItem:#Exchange", "Subject": subject, "Sensitivity": "Normal", "ReminderIsSet": false,
        "Body": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<p>x</p>"}, "IsAllDayEvent": false,
        "Start": "2027-03-01T08:00:00.000", "End": "2027-03-01T08:30:00.000", "FreeBusyType": "Tentative", "Location": location("Room 1")});
    ev.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    ev
}

async fn create(e: &Env, u: &User, ev: Value, send: &str) -> Value {
    let m = call(e, u, "CreateCalendarEvent", json!({"__type": "CreateItemRequest:#Exchange", "Items": [ev], "SendMeetingInvitations": send,
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}}})).await;
    m["Items"][0]["ItemId"].clone()
}

fn item_id(id: &Value) -> Value {
    json!({"__type": "ItemId:#Exchange", "Id": id["Id"], "ChangeKey": id["ChangeKey"]})
}

async fn get_event(e: &Env, u: &User, id: Value) -> Value {
    let m = call(e, u, "GetCalendarEvent", json!({"__type": "GetCalendarEventRequest:#Exchange", "EventIds": [id],
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}})).await;
    m["Items"][0].clone()
}

#[tokio::test]
async fn series_is_created_opened_and_updated() {
    let e = env().await;
    let alice = user(&e, "alice").await;
    let daily = json!({"__type": "RecurrenceType:#Exchange", "RecurrencePattern": {"__type": "DailyRecurrence:#Exchange", "Interval": 1},
        "RecurrenceRange": {"__type": "NumberedRecurrence:#Exchange", "StartDate": "2027-03-01", "NumberOfOccurrences": 3}});
    let id = create(&e, &alice, event("Series", json!({"Recurrence": daily})), "SendToNone").await;
    // "Edit series" names the series by one of its ids.
    let master = get_event(&e, &alice, json!({"__type": "RecurringMasterItemId:#Exchange", "OccurrenceId": id["Id"]})).await;
    assert_eq!(master["CalendarItemType"], "RecurringMaster", "{master}");
    assert_eq!(master["Recurrence"]["RecurrencePattern"]["__type"], "DailyRecurrence:#Exchange", "{master}");
    assert_eq!(master["FreeBusyType"], "Tentative", "{master}");
    assert_eq!(master["Location"]["DisplayName"], "Room 1", "{master}");
    let set = |uri: &str, mut item: Value| {
        item["__type"] = json!("CalendarItem:#Exchange");
        json!({"__type": "SetItemField:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": uri}, "Item": item})
    };
    let iid = item_id(&master["ItemId"]);
    call(&e, &alice, "UpdateCalendarEvent", json!({"__type": "UpdateCalendarEventRequest:#Exchange", "EventId": iid,
        "ItemChange": {"__type": "ItemChange:#Exchange", "ItemId": iid, "Updates": [
            set("LegacyFreeBusyStatus", json!({"FreeBusyType": "Free"})), set("EnhancedLocation", json!({"Location": location("Room 2")}))]}})).await;
    let after = get_event(&e, &alice, json!({"__type": "ItemId:#Exchange", "Id": id["Id"]})).await;
    assert_eq!((after["FreeBusyType"].as_str(), after["Location"]["DisplayName"].as_str()), (Some("Free"), Some("Room 2")), "{after}");
}

/// The message of the reading pane of a conversation whose subject starts with `subject`.
async fn message(e: &Env, u: &User, subject: &str) -> Value {
    for _ in 0..100 {
        let rows = call(e, u, "FindItem", json!({"ItemShape": {"BaseShape": "Default"}, "Traversal": "Shallow",
            "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "inbox"}]})).await;
        let found = rows["RootFolder"]["Items"].as_array().into_iter().flatten().find(|i| i["Subject"].as_str().is_some_and(|s| s.starts_with(subject))).cloned();
        if let Some(row) = found {
            let got = call(e, u, "GetItem", json!({"ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "ConversationId"}]},
                "ItemIds": [item_id(&row["ItemId"])]})).await;
            let c = call(e, u, "GetConversationItems", json!({"__type": "GetConversationItemsRequest:#Exchange", "ShapeName": "ItemPart",
                "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": got["Items"][0]["ConversationId"], "SyncState": ""}],
                "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"}, "MaxItemsToReturn": 20})).await;
            let nodes = c["Conversation"]["ConversationNodes"].as_array().unwrap();
            return nodes.iter().flat_map(|n| n["Items"].as_array().unwrap()).find(|i| i["Subject"].as_str().is_some_and(|s| s.starts_with(subject))).unwrap().clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("{subject:?} did not arrive");
}

#[tokio::test]
async fn meeting_is_shown_answered_and_the_proposal_shown() {
    let e = env().await;
    let (alice, bob) = (user(&e, "alice").await, user(&e, "bob").await);
    let attendee = json!([{"__type": "AttendeeType:#Exchange", "Mailbox": {"__type": "EmailAddress:#Exchange", "RoutingType": "SMTP", "EmailAddress": "bob@example.test", "Name": "Bob"}}]);
    create(&e, &alice, event("Planning", json!({"RequiredAttendees": attendee})), "SendToAllAndSaveCopy").await;
    let m = message(&e, &bob, "Planning").await;
    // Lab: the reading pane's item names its type, and has the When and Where of the meeting.
    assert_eq!(m["__type"], "MeetingRequestMessageType:#Exchange", "{m}");
    assert_eq!(m["Location"]["DisplayName"], "Room 1", "{m}");
    assert!(m["Start"].is_string() && m["ResponseType"] == "NoResponseReceived", "{m}");
    let cal = call(&e, &bob, "FindItem", json!({"ItemShape": {"BaseShape": "Default"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}]})).await;
    let id = item_id(&cal["RootFolder"]["Items"][0]["ItemId"]);
    call(&e, &bob, "RespondToCalendarEvent", json!({"__type": "RespondToCalendarEventRequest:#Exchange", "EventId": id, "Response": "Tentative", "SendResponse": true,
        "Notes": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": "<html><body><p>see <b>you</b></p></body></html>"},
        "ProposedStartTime": "2027-03-01T10:00:00.000", "ProposedEndTime": "2027-03-01T10:30:00.000"})).await;
    let r = message(&e, &alice, "New Time Proposed").await;
    assert_eq!(r["__type"], "MeetingResponseMessageType:#Exchange", "{r}");
    assert_eq!((r["ProposedStart"].as_str(), r["ProposedEnd"].as_str()), (Some("2027-03-01T10:00:00Z"), Some("2027-03-01T10:30:00Z")), "{r}");
    // The HTML note is the body of the response, not its text.
    let body = r["UniqueBody"]["Value"].as_str().unwrap_or_default();
    assert!(body.contains("<b>you</b>"), "{body}");
}

/// A request of a browser whose mailbox zone is `zone`.
async fn call_in(e: &Env, u: &User, zone: &str, action: &str, body: Value) -> Value {
    let mut req = request(body);
    req["Header"]["TimeZoneContext"]["TimeZoneDefinition"]["Id"] = json!(zone);
    let r = service(e, &u.cookies, &u.canary, action, &req).await;
    assert_eq!(r.status, StatusCode::OK, "{action}: {}", r.body);
    let body = r.json()["Body"].clone();
    let first = body["ResponseMessages"]["Items"][0].clone();
    let m = if first.is_null() { body } else { first };
    assert_eq!(m["ResponseCode"], "NoError", "{action}: {m}");
    m
}

/// Start and end as the store has them (a request in UTC).
async fn times(e: &Env, u: &User, id: &Value) -> (String, String) {
    let ev = get_event(e, u, json!({"__type": "ItemId:#Exchange", "Id": id["Id"]})).await;
    (ev["Start"].as_str().unwrap_or_default().to_owned(), ev["End"].as_str().unwrap_or_default().to_owned())
}

/// The form sends times without an offset: they are wall-clock times of the mailbox's zone, for a new event and for a change.
#[tokio::test]
async fn form_times_are_in_the_mailbox_zone() {
    let e = env().await;
    let alice = user(&e, "alice").await;
    for (zone, made, moved) in [
        ("Pacific Standard Time", ["2027-03-01T16:00:00Z", "2027-03-01T16:30:00Z"], ["2027-03-02T18:00:00Z", "2027-03-02T19:00:00Z"]),
        ("Tokyo Standard Time", ["2027-02-28T23:00:00Z", "2027-02-28T23:30:00Z"], ["2027-03-02T01:00:00Z", "2027-03-02T02:00:00Z"]),
    ] {
        let save = json!({"__type": "CreateItemRequest:#Exchange", "Items": [event("Zoned", json!({}))], "SendMeetingInvitations": "SendToNone",
            "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}}});
        let id = call_in(&e, &alice, zone, "CreateCalendarEvent", save).await["Items"][0]["ItemId"].clone();
        assert_eq!(times(&e, &alice, &id).await, (made[0].to_owned(), made[1].to_owned()), "{zone}");
        let set = |field: &str, value: &str| {
            json!({"__type": "SetItemField:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": field},
                "Item": {"__type": "CalendarItem:#Exchange", field: value}})
        };
        let iid = item_id(&id);
        // Created in one zone, moved from a browser in another: the request's zone counts.
        let other = if zone.starts_with("Tokyo") { "Pacific Standard Time" } else { "Tokyo Standard Time" };
        let first = call_in(&e, &alice, zone, "UpdateCalendarEvent", json!({"__type": "UpdateCalendarEventRequest:#Exchange", "EventId": iid,
            "ItemChange": {"__type": "ItemChange:#Exchange", "ItemId": iid, "Updates": [set("Start", "2027-03-02T10:00:00.000"), set("End", "2027-03-02T11:00:00.000")]}})).await;
        assert_eq!(times(&e, &alice, &id).await, (moved[0].to_owned(), moved[1].to_owned()), "{zone}: {first}");
        let iid = item_id(&first["Items"][0]["ItemId"]);
        call_in(&e, &alice, other, "UpdateCalendarEvent", json!({"__type": "UpdateCalendarEventRequest:#Exchange", "EventId": iid,
            "ItemChange": {"__type": "ItemChange:#Exchange", "ItemId": iid, "Updates": [set("Start", "2027-03-03T10:00:00.000"), set("End", "2027-03-03T11:00:00.000")]}})).await;
        let expected = if other.starts_with("Tokyo") { ("2027-03-03T01:00:00Z", "2027-03-03T02:00:00Z") } else { ("2027-03-03T18:00:00Z", "2027-03-03T19:00:00Z") };
        assert_eq!(times(&e, &alice, &id).await, (expected.0.to_owned(), expected.1.to_owned()), "{zone} from {other}");
    }
}

/// The client saves a recipient it has not seen into the Recipient Cache (`CreatePersona` at every start).
#[tokio::test]
async fn persona_is_created_in_the_recipient_cache() {
    let e = env().await;
    let alice = user(&e, "alice").await;
    let parent = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "recipientcache"}});
    let updates = json!([{"__type": "PersonaPropertyUpdate:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaDisplayNames"}, "OldValue": "", "NewValue": "Carol"},
        {"__type": "PersonaPropertyUpdate:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "PersonaEmails1"}, "OldValue": "", "NewValue": "carol@example.test"}]);
    let r = service(&e, &alice.cookies, &alice.canary, "CreatePersona", &json!({"request": {"__type": "CreatePersonaJsonRequest:#Exchange", "Header": {"RequestServerVersion": "Exchange2013",
        "TimeZoneContext": {"TimeZoneDefinition": {"Id": "Pacific Standard Time"}}},
        "Body": {"__type": "CreatePersonaRequest:#Exchange", "PersonaId": {"Id": "AAUQAC7v6PP67s9Su00Jtqi6Zpk="}, "PersonTypeString": "Person", "PropertyUpdates": updates, "ParentFolderId": parent}}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["DisplayName"], "Carol", "{}", r.body);
    // It is not a contact of the Contacts folder.
    let found = call(&e, &alice, "FindItem", json!({"ItemShape": {"BaseShape": "Default"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "contacts"}]})).await;
    assert_eq!(found["RootFolder"]["TotalItemsInView"], 0, "{found}");
}

#[tokio::test]
async fn meeting_is_forwarded_from_the_event_form() {
    let e = env().await;
    let (alice, carol) = (user(&e, "alice").await, user(&e, "carol").await);
    let attendee = |name: &str, address: &str| json!({"Name": name, "EmailAddress": address, "RoutingType": "SMTP", "MailboxType": "Mailbox"});
    let bob = json!([{"__type": "AttendeeType:#Exchange", "Mailbox": {"__type": "EmailAddress:#Exchange", "RoutingType": "SMTP", "EmailAddress": "bob@example.test", "Name": "Bob"}}]);
    const ZONE: &str = "Pacific Standard Time";
    let save = json!({"__type": "CreateItemRequest:#Exchange", "Items": [event("Review", json!({"RequiredAttendees": bob}))], "SendMeetingInvitations": "SendToAllAndSaveCopy",
        "SavedItemFolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"}}});
    let id = call_in(&e, &alice, ZONE, "CreateCalendarEvent", save).await["Items"][0]["ItemId"].clone();
    let m = call_in(&e, &alice, ZONE, "CreateItem", json!({"__type": "CreateItemRequest:#Exchange", "MessageDisposition": "SaveOnly", "ShapeName": "MailCompose",
        "ItemShape": {"__type": "ItemResponseShape:#Exchange", "BaseShape": "IdOnly"},
        "Items": [{"__type": "ForwardItem:#Exchange", "ReferenceItemId": item_id(&id), "Subject": "Fw: ", "ToRecipients": [],
            "NewBodyContent": {"__type": "BodyContentType:#Exchange", "BodyType": "HTML", "Value": ""}}]})).await;
    let draft = m["Items"][0].clone();
    assert_eq!(draft["__type"], "MeetingRequestMessageType:#Exchange", "{draft}");
    assert_eq!((draft["Subject"].as_str(), draft["Start"].as_str()), (Some("FW: Review"), Some("2027-03-01T08:00:00-08:00")), "{draft}");
    let body = draft["Body"]["Value"].as_str().unwrap_or_default();
    assert!(body.contains("When:</b> Monday, March 1, 2027 8:00 AM-8:30 AM.") && body.contains("Where:</b> Room 1"), "{body}");
    let iid = item_id(&draft["ItemId"]);
    call(&e, &alice, "UpdateItem", json!({"__type": "UpdateItemRequest:#Exchange", "MessageDisposition": "SendAndSaveCopy", "ConflictResolution": "AlwaysOverwrite",
        "ItemChanges": [{"__type": "ItemChange:#Exchange", "ItemId": iid, "Updates": [{"__type": "SetItemField:#Exchange",
            "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "ToRecipients"},
            "Item": {"__type": "Message:#Exchange", "ToRecipients": [attendee("Carol", "carol@example.test")]}}]}]})).await;
    let got = message(&e, &carol, "FW: Review").await;
    assert_eq!(got["__type"], "MeetingRequestMessageType:#Exchange", "{got}");
    assert_eq!(got["Location"]["DisplayName"], "Room 1", "{got}");
    let drafts = call(&e, &alice, "FindItem", json!({"ItemShape": {"BaseShape": "Default"}, "Traversal": "Shallow",
        "ParentFolderIds": [{"__type": "DistinguishedFolderId:#Exchange", "Id": "drafts"}]})).await;
    assert_eq!(drafts["RootFolder"]["TotalItemsInView"], 0, "{drafts}");
}
