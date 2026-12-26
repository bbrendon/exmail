//! The calendar event commands of the OWA calendar surface: `DeleteCalendarEvent`, `CancelCalendarEvent`,
//! `RespondToCalendarEvent` and `UpdateCalendarEvent` (`Microsoft.Exchange.Services.Wcf`, built on
//! `Microsoft.Exchange.Entities.Calendaring.EntitySets.EventCommands`). Exchange runs them as entity commands on the event
//! of `EventId`; exmail runs the same decisions over its EWS operations (`DeleteItem`, `CancelCalendarItem`, `AcceptItem` ...).
//!
//! The first three answer a `SingleResponseMessage` (`ResponseCode`, `ResponseClass`, `MessageText`) in the body; an error of
//! the command (`ServiceErrors`: `InvalidRequestException` is `ErrorInvalidRequest`, a missing event `ErrorItemNotFound`) is an
//! error message with HTTP 200, not a fault. `UpdateCalendarEvent` answers an `UpdateItemResponse`
//! (`UpdateCalendarEventResponse.ToUpdateItemResponse`).

use crate::{Req, actions::Answer, calendar, service};
use ex_store::Account;
use serde_json::{Value, json};

type Failure = (String, String);

fn header() -> Value {
    json!({"ServerVersionInfo": calendar::server_version_info()})
}

fn success() -> Answer {
    Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success"}}))
}

fn failure((code, text): Failure) -> Answer {
    Answer::Json(json!({"Header": header(), "Body": {"MessageText": text, "ResponseCode": code, "ResponseClass": "Error"}}))
}

fn invalid_request() -> Failure {
    ("ErrorInvalidRequest".into(), "The request is invalid.".into())
}

/// `BaseCalendarEventRequest.Validate`: no event id is `ErrorInvalidIdMalformedException`.
fn event_id(req: &Value) -> Result<String, Failure> {
    req["Body"]["EventId"]["Id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned).ok_or(("ErrorInvalidIdMalformed".into(), "Id is malformed.".into()))
}

fn id_json(id: &str) -> Value {
    json!({"__type": "ItemId:#Exchange", "Id": id})
}

/// One EWS call whose only response message must be a success; its message otherwise.
async fn ews(r: &Req, acct: &Account, req: &Value, action: &str, body: Value) -> Result<Value, Failure> {
    let call = json!({"Header": req.get("Header").cloned().unwrap_or_else(|| json!({})), "Body": body});
    let v = service::run_ews(&r.state, acct, action, &call).await?;
    let m = v.pointer("/Body/ResponseMessages/Items/0").cloned().unwrap_or(Value::Null);
    if m["ResponseClass"] == "Error" {
        return Err((m["ResponseCode"].as_str().unwrap_or("ErrorInternalServerError").to_owned(), m["MessageText"].as_str().unwrap_or_default().to_owned()));
    }
    Ok(v)
}

/// What the commands decide on: `Event.IsOrganizer`, `IsCancelled`, `ResponseRequested`.
struct EventState {
    is_organizer: bool,
    is_cancelled: bool,
    response_requested: bool,
    is_meeting: bool,
}

async fn read_event(r: &Req, acct: &Account, req: &Value, id: &str) -> Result<EventState, Failure> {
    let props = ["IsMeeting", "IsCancelled", "IsResponseRequested", "Organizer", "ItemClass"];
    let props: Vec<Value> = props.iter().map(|p| json!({"__type": "PropertyUri:#Exchange", "FieldURI": p})).collect();
    let v = ews(r, acct, req, "GetItem", json!({"ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": props}, "ItemIds": [id_json(id)]})).await?;
    let it = v.pointer("/Body/ResponseMessages/Items/0/Items/0").cloned().unwrap_or(Value::Null);
    if !it["ItemClass"].as_str().is_some_and(|c| c.to_ascii_lowercase().starts_with("ipm.appointment")) {
        return Err(("ErrorItemNotFound".into(), "The specified object was not found in the store.".into()));
    }
    // An appointment without an organizer is the user's own (`Event.IsOrganizer`).
    let organizer = it.pointer("/Organizer/Mailbox/EmailAddress").and_then(Value::as_str).unwrap_or_default();
    let mine = organizer.is_empty() || organizer.eq_ignore_ascii_case(&acct.primary_address);
    Ok(EventState {
        is_organizer: mine,
        is_cancelled: it["IsCancelled"] == true,
        // `IsResponseRequested` defaults to true in EWS when the property is absent.
        response_requested: it["IsResponseRequested"] != false,
        is_meeting: it["IsMeeting"] == true,
    })
}

/// The item's current ChangeKey (`GetItem` with the IdOnly shape).
async fn change_key(r: &Req, acct: &Account, req: &Value, id: &str) -> Result<Option<String>, Failure> {
    let v = ews(r, acct, req, "GetItem", json!({"ItemShape": {"BaseShape": "IdOnly"}, "ItemIds": [id_json(id)]})).await?;
    Ok(v.pointer("/Body/ResponseMessages/Items/0/Items/0/ItemId/ChangeKey").and_then(Value::as_str).map(str::to_owned))
}

async fn delete_item(r: &Req, acct: &Account, req: &Value, id: &str, cancellations: &str) -> Result<(), Failure> {
    ews(r, acct, req, "DeleteItem", json!({"DeleteType": "MoveToDeletedItems", "SendMeetingCancellations": cancellations, "ItemIds": [id_json(id)]})).await.map(|_| ())
}

/// `CreateItem` with one response object (`AcceptItem`, `DeclineItem`, `CancelCalendarItem` ...); the id of the draft it saved.
async fn create_response(r: &Req, acct: &Account, req: &Value, disposition: &str, item: Value) -> Result<Option<String>, Failure> {
    let v = ews(r, acct, req, "CreateItem", json!({"MessageDisposition": disposition, "Items": [item]})).await?;
    Ok(v.pointer("/Body/ResponseMessages/Items/0/Items/0/ItemId/Id").and_then(Value::as_str).map(str::to_owned))
}

/// `DeleteCalendarEvent`: the organizer cancels the event (the cancellation goes to the attendees of a meeting) and it moves to
/// Deleted Items; an attendee declines it, with a response when the organizer asked for one; an event that is cancelled or wants
/// no response is only moved to Deleted Items.
pub async fn delete_calendar_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    match delete(r, acct, req).await {
        Ok(()) => success(),
        Err(f) => failure(f),
    }
}

async fn delete(r: &Req, acct: &Account, req: &Value) -> Result<(), Failure> {
    let id = event_id(req)?;
    let ev = read_event(r, acct, req, &id).await?;
    if ev.is_organizer {
        return delete_item(r, acct, req, &id, if ev.is_meeting { "SendToAllAndSaveCopy" } else { "SendToNone" }).await;
    }
    if ev.is_cancelled || !ev.response_requested {
        return delete_item(r, acct, req, &id, "SendToNone").await;
    }
    // `Respond(Declined, SendResponse)`; `CleanUpDeclinedEvent` then moves the event to Deleted Items (a decline already does).
    create_response(r, acct, req, "SendAndSaveCopy", json!({"__type": "DeclineItem:#Exchange", "ReferenceItemId": id_json(&id)})).await?;
    let _ = delete_item(r, acct, req, &id, "SendToNone").await;
    Ok(())
}

/// `CancelCalendarEvent`: the organizer cancels a meeting with the notes as the cancellation's body, then the event is deleted.
pub async fn cancel_calendar_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    match cancel(r, acct, req).await {
        Ok(()) => success(),
        Err(f) => failure(f),
    }
}

async fn cancel(r: &Req, acct: &Account, req: &Value) -> Result<(), Failure> {
    let id = event_id(req)?;
    read_event(r, acct, req, &id).await?;
    // Exchange's CancelEvent works on the store object; over EWS the cancellation must name the item's current ChangeKey
    // (CancelCalendarItem without one is ErrorChangeKeyRequiredForWriteOperations).
    let mut reference = id_json(&id);
    if let Some(ck) = change_key(r, acct, req, &id).await? {
        reference["ChangeKey"] = json!(ck);
    }
    let mut item = json!({"__type": "CancelCalendarItem:#Exchange", "ReferenceItemId": reference});
    if let Some(n) = req["Body"]["Notes"].as_object() {
        // `BodyContentType`: the text and its type (`Text` unless `HTML`).
        let html = n.get("BodyType").and_then(Value::as_str) == Some("HTML");
        item["NewBodyContent"] = json!({"__type": "BodyContentType:#Exchange", "BodyType": if html { "HTML" } else { "Text" }, "Value": n.get("Value").and_then(Value::as_str).unwrap_or_default()});
    }
    create_response(r, acct, req, "SendAndSaveCopy", item).await.map(|_| ())
}

/// `RespondToCalendarEvent`: accept, tentatively accept or decline. Refused (`InvalidRequestException`, `ErrorInvalidRequest`)
/// when a response is to be sent but the organizer asked for none, for the organizer and for a cancelled event. A response the
/// user does not send is not saved as a draft; a declined event moves to Deleted Items; `MeetingRequestIdToBeDeleted` moves
/// the request message there too.
pub async fn respond_to_calendar_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    match respond(r, acct, req).await {
        Ok(()) => success(),
        Err(f) => failure(f),
    }
}

async fn respond(r: &Req, acct: &Account, req: &Value) -> Result<(), Failure> {
    let id = event_id(req)?;
    let b = &req["Body"];
    // `Response` is the `ResponseTypeType` name; anything else is `Unknown`, which no response object stands for.
    let kind = match b["Response"].as_str() {
        Some("Accept") => "AcceptItem",
        Some("Tentative") => "TentativelyAcceptItem",
        Some("Decline") => "DeclineItem",
        _ => return Err(invalid_request()),
    };
    let send = b["SendResponse"] == true;
    let ev = read_event(r, acct, req, &id).await?;
    if (!ev.response_requested && send) || ev.is_organizer || ev.is_cancelled {
        return Err(invalid_request());
    }
    let mut item = json!({"__type": format!("{kind}:#Exchange"), "ReferenceItemId": id_json(&id)});
    if let Some(n) = b["Notes"].as_object().filter(|n| n.get("Value").and_then(Value::as_str).is_some_and(|v| !v.is_empty())) {
        let html = n.get("BodyType").and_then(Value::as_str) == Some("HTML");
        item["Body"] = json!({"__type": "BodyContentType:#Exchange", "BodyType": if html { "HTML" } else { "Text" }, "Value": n["Value"]});
    }
    // `ProposedEndTime` is parsed only when `ProposedStartTime` is given (`GetEntityCommandParameters`).
    if let (Some(s), Some(e)) = (b["ProposedStartTime"].as_str().filter(|s| !s.is_empty()), b["ProposedEndTime"].as_str().filter(|s| !s.is_empty())) {
        item["ProposedStart"] = json!(s);
        item["ProposedEnd"] = json!(e);
    }
    let draft = create_response(r, acct, req, if send { "SendAndSaveCopy" } else { "SaveOnly" }, item).await?;
    if !send && let Some(d) = draft {
        let _ = ews(r, acct, req, "DeleteItem", json!({"DeleteType": "HardDelete", "SendMeetingCancellations": "SendToNone", "ItemIds": [id_json(&d)]})).await;
    }
    if kind == "DeclineItem" {
        // The decline already took the event off the calendar when it is a meeting; a plain delete covers the rest.
        let _ = delete_item(r, acct, req, &id, "SendToNone").await;
    }
    if let Some(m) = b["MeetingRequestIdToBeDeleted"].as_str().filter(|m| !m.is_empty()) {
        let _ = ews(r, acct, req, "UpdateItem", json!({"ConflictResolution": "AlwaysOverwrite", "MessageDisposition": "SaveOnly", "ItemChanges": [{"__type": "ItemChange:#Exchange", "ItemId": id_json(m),
            "Updates": [{"__type": "SetItemField:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": "IsRead"}, "Item": {"__type": "Message:#Exchange", "IsRead": true}}]}]})).await;
        let _ = delete_item(r, acct, req, m, "SendToNone").await;
    }
    Ok(())
}

/// `RespondToMeetingMessage`: the answer to a meeting request message in the inbox. The response goes to the correlated event
/// (the calendar item the request made or updates) like `RespondToCalendarEvent`, then the message is read and moves to
/// Deleted Items (`RespondToMeetingRequestMessage.OnExecute`).
pub async fn respond_to_meeting_message(r: &Req, acct: &Account, req: &Value) -> Answer {
    match respond_to_message(r, acct, req).await {
        Ok(()) => success(),
        Err(f) => failure(f),
    }
}

async fn respond_to_message(r: &Req, acct: &Account, req: &Value) -> Result<(), Failure> {
    let b = &req["Body"];
    let id = b["MeetingMessageId"]["Id"].as_str().filter(|s| !s.is_empty()).ok_or(("ErrorInvalidIdMalformed".to_owned(), "Id is malformed.".to_owned()))?;
    let kind = match b["Response"].as_str() {
        Some("Accept") => "AcceptItem",
        Some("Tentative") => "TentativelyAcceptItem",
        Some("Decline") => "DeclineItem",
        _ => return Err(invalid_request()),
    };
    // Only a meeting request can be answered (`MeetingRequestMessageDataProvider.BindToWrite`).
    let store_id = ex_ews::EwsIds::new(acct).item_store_id(id).ok_or(("ErrorInvalidIdMalformed".to_owned(), "Id is malformed.".to_owned()))?;
    let msg = r.state.store.item(acct.id, store_id).await.map_err(|_| ("ErrorItemNotFound".to_owned(), "The specified object was not found in the store.".to_owned()))?;
    if !msg.item_class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.request") {
        return Err(invalid_request());
    }
    let send = b["SendResponse"] == true;
    let mut item = json!({"__type": format!("{kind}:#Exchange"), "ReferenceItemId": id_json(id)});
    if let Some(n) = b["Notes"].as_object().filter(|n| n.get("Value").and_then(Value::as_str).is_some_and(|v| !v.is_empty())) {
        let html = n.get("BodyType").and_then(Value::as_str) == Some("HTML");
        item["Body"] = json!({"__type": "BodyContentType:#Exchange", "BodyType": if html { "HTML" } else { "Text" }, "Value": n["Value"]});
    }
    if let (Some(s), Some(e)) = (b["ProposedStartTime"].as_str().filter(|s| !s.is_empty()), b["ProposedEndTime"].as_str().filter(|s| !s.is_empty())) {
        item["ProposedStart"] = json!(s);
        item["ProposedEnd"] = json!(e);
    }
    let draft = create_response(r, acct, req, if send { "SendAndSaveCopy" } else { "SaveOnly" }, item).await?;
    if !send && let Some(d) = draft {
        let _ = ews(r, acct, req, "DeleteItem", json!({"DeleteType": "HardDelete", "SendMeetingCancellations": "SendToNone", "ItemIds": [id_json(&d)]})).await;
    }
    // `meetingRequest.IsRead = true`, then `Delete(MoveToDeletedItems)`.
    if !msg.flags.contains(ex_store::Flags::SEEN) {
        let _ = r.state.store.set_flags(acct.id, msg.id, msg.flags.with(ex_store::Flags::SEEN), None).await;
    }
    // The response may have moved the request already (a moved item has a new id), so the delete binds to the item as it is now.
    let Ok(now) = r.state.store.item(acct.id, msg.id).await else { return Ok(()) };
    delete_item(r, acct, req, &ex_ews::EwsIds::new(acct).item_of(&now), "SendToNone").await
}

/// The members of a calendar event whose change goes to the attendees (`WellKnownEventPropertyGroups.ForceSendUpdateProperties`).
const FORCE_SEND: &[&str] = &[
    "Subject", "Location", "EnhancedLocation", "Start", "End", "Recurrence", "StartTimeZone", "EndTimeZone", "StartTimeZoneId", "EndTimeZoneId",
    "Sensitivity", "Body", "Attachments", "IsAllDayEvent", "DoNotForwardMeeting",
];
const ATTENDEES: &[&str] = &["RequiredAttendees", "OptionalAttendees", "Resources"];

/// The field a `SetItemField` / `AppendToItemField` / `DeleteItemField` update names: the `FieldURI` of its path, else
/// the member of its item.
fn updated_fields(change: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for u in change["Updates"].as_array().into_iter().flatten() {
        if let Some(f) = u.pointer("/Path/FieldURI").and_then(Value::as_str) {
            out.push(f.rsplit(':').next().unwrap_or(f).to_owned());
        }
        if let Some(o) = u.get("Item").and_then(Value::as_object) {
            out.extend(o.keys().filter(|k| *k != "__type").cloned());
        }
    }
    out
}

/// `UpdateEvent.CalculateSendMeetingMessagesMode`: the update goes to all attendees when `ShouldSendUpdateToAttendees` says so or
/// a member of the force-send group changes, only to the added or removed attendees when the attendees are all that changed
/// of that group, and to nobody otherwise. (The comparison with the stored values is the EWS update's own.)
fn send_mode(fields: &[String], force: bool) -> &'static str {
    let listed = |set: &[&str]| fields.iter().any(|f| set.contains(&f.as_str()));
    if force || listed(FORCE_SEND) {
        "SendToAllAndSaveCopy"
    } else if listed(ATTENDEES) {
        "SendToChangedAndSaveCopy"
    } else {
        "SendToNone"
    }
}

/// An event whose start or end changes takes the request's zone, whatever zone it had (a time without an offset is a
/// wall-clock time of that zone): the zone updates go before the times they apply to.
fn name_event_zone(req: &Value, change: &mut Value) {
    let Ok(zone) = service::request_zone(req).map(|z| z.zone()) else { return };
    let Some(id) = zone.windows_name().filter(|_| !zone.is_utc()) else { return };
    let Some(updates) = change["Updates"].as_array_mut() else { return };
    let mut zones = Vec::new();
    for (time, field) in [("Start", "StartTimeZone"), ("End", "EndTimeZone")] {
        let timed = updates.iter().any(|u| u["Item"][time].is_string());
        let named = updates.iter().any(|u| u["Item"].get(field).is_some());
        if timed && !named {
            zones.push(json!({"__type": "SetItemField:#Exchange", "Path": {"__type": "PropertyUri:#Exchange", "FieldURI": field},
                "Item": {"__type": "CalendarItem:#Exchange", field: {"__type": "TimeZoneDefinitionType:#Exchange", "Id": id}}}));
        }
    }
    updates.splice(0..0, zones);
}

/// `UpdateCalendarEvent`: applies the request's `ItemChange` to the event (`CalendarEventTranslator.SetPropertiesFromItemChangeOnEntity`:
/// a change of the `Location` property takes its display name; the form's `EnhancedLocation` change stays the object) and answers
/// the `UpdateItem` response of the event's id.
pub async fn update_calendar_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    let id = match event_id(req) {
        Ok(i) => i,
        Err(f) => return failure(f),
    };
    let b = &req["Body"];
    let Some(change) = b["ItemChange"].as_object().filter(|c| c.get("Updates").is_some_and(Value::is_array)) else { return failure(invalid_request()) };
    let mut change = Value::Object(change.clone());
    let fields = updated_fields(&change);
    change["ItemId"] = id_json(&id);
    for u in change["Updates"].as_array_mut().into_iter().flatten() {
        let text = u["Path"]["FieldURI"].as_str().is_some_and(|f| f == "Location" || f == "calendar:Location");
        if text
            && let Some(item) = u.get_mut("Item").and_then(Value::as_object_mut)
            && let Some(loc) = item.get("Location").filter(|l| l.is_object())
        {
            let name = loc["DisplayName"].as_str().unwrap_or_default().to_owned();
            item.insert("Location".into(), json!(name));
        }
    }
    let mode = send_mode(&fields, b["ShouldSendUpdateToAttendees"] == true);
    name_event_zone(req, &mut change);
    let body = json!({"ConflictResolution": "AlwaysOverwrite", "MessageDisposition": "SaveOnly", "SendMeetingInvitationsOrCancellations": mode, "ItemChanges": [change]});
    let call = json!({"Header": req.get("Header").cloned().unwrap_or_else(|| json!({})), "Body": body});
    match service::run_ews(&r.state, acct, "UpdateItem", &call).await {
        Ok(v) => Answer::Json(v),
        Err(f) => failure(f),
    }
}

/// `RefreshCalendarEvent`: only does work when the `RefreshCalendarEventInvoke` flight is on, which on-premises it is not; the
/// event is still bound first, so a missing id or event answers as it does there.
pub async fn refresh_calendar_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    let run = async {
        let id = event_id(req)?;
        read_event(r, acct, req, &id).await.map(|_| ())
    };
    match run.await {
        Ok(()) => success(),
        Err(f) => failure(f),
    }
}

/// `ForwardCalendarEvent`: a meeting is forwarded as its meeting request to the forwardees (the organizer is told with a
/// `MeetingForwardNotification` when somebody else forwards); an appointment goes as a message that quotes it. A meeting that is
/// marked "do not forward" cannot be forwarded by an attendee.
pub async fn forward_calendar_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    match forward(r, acct, req).await {
        Ok(()) => success(),
        Err(f) => failure(f),
    }
}

async fn forward(r: &Req, acct: &Account, req: &Value) -> Result<(), Failure> {
    let id = event_id(req)?;
    let body = &req["Body"];
    let forwardees: Vec<(String, String)> = body["Forwardees"]
        .as_array()
        .into_iter()
        .flatten()
        .take(500)
        .filter_map(|f| f["EmailAddress"].as_str().filter(|a| !a.is_empty()).map(|a| (f["Name"].as_str().unwrap_or_default().to_owned(), a.to_owned())))
        .collect();
    if forwardees.is_empty() {
        return Err(("ErrorInvalidArgument".into(), "A message needs to have at least one recipient.".into()));
    }
    let ev = read_event(r, acct, req, &id).await?;
    if ev.is_meeting {
        return forward_meeting(r, acct, req, &id, forwardees).await;
    }
    let to: Vec<Value> = forwardees
        .iter()
        .map(|(n, a)| json!({"__type": "EmailAddressWrapper:#Exchange", "Name": n, "EmailAddress": a, "RoutingType": "SMTP", "MailboxType": "Mailbox"}))
        .collect();
    // A calendar item cannot be the reference of EWS `ForwardItem`: the forward is a new message "FW: subject" that quotes the event.
    let props = ["Subject", "Start", "End", "Location", "Organizer"];
    let props: Vec<Value> = props.iter().map(|p| json!({"__type": "PropertyUri:#Exchange", "FieldURI": format!("{}{p}", if *p == "Subject" { "item:" } else { "calendar:" })})).collect();
    let v = ews(r, acct, req, "GetItem", json!({"ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": props}, "ItemIds": [id_json(&id)]})).await?;
    let ev = v.pointer("/Body/ResponseMessages/Items/0/Items/0").cloned().unwrap_or(Value::Null);
    let text = |k: &str| ev[k].as_str().unwrap_or_default().to_owned();
    let subject = text("Subject");
    let notes = body["Notes"]["Value"].as_str().unwrap_or_default();
    let html = body["Notes"]["BodyType"].as_str() == Some("HTML");
    let quoted = format!("Subject: {subject}\r\nWhen: {} - {}\r\nWhere: {}\r\nOrganizer: {}", text("Start"), text("End"), text("Location"), ev.pointer("/Organizer/Mailbox/EmailAddress").and_then(Value::as_str).unwrap_or_default());
    let content = if html { format!("{notes}<hr>{}", quoted.replace("\r\n", "<br>")) } else { format!("{notes}\r\n\r\n{quoted}") };
    let mut item = json!({"__type": "Message:#Exchange", "Subject": format!("FW: {subject}"), "ToRecipients": to,
        "Body": {"__type": "BodyContentType:#Exchange", "BodyType": if html { "HTML" } else { "Text" }, "Value": content}});
    if let Some(imp) = body["Importance"].as_str() {
        item["Importance"] = json!(imp);
    }
    create_response(r, acct, req, "SendAndSaveCopy", item).await.map(|_| ())
}

/// The forward of a meeting: the meeting request of the stored calendar item to the forwardees.
async fn forward_meeting(r: &Req, acct: &Account, req: &Value, id: &str, forwardees: Vec<(String, String)>) -> Result<(), Failure> {
    use ex_assist::Host;
    let body = &req["Body"];
    let not_found = || ("ErrorItemNotFound".to_owned(), "The specified object was not found in the store.".to_owned());
    let store_id = ex_ews::EwsIds::new(acct).item_store_id(id).ok_or_else(not_found)?;
    let item = r.state.store.item(acct.id, store_id).await.map_err(|_| not_found())?;
    let mut cal = ex_pim::CalendarItem::from_props(&item.props);
    // `DoNotForwardMeeting` as EWS reports it for the item.
    let v = ews(r, acct, req, "GetItem", json!({"ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "DoNotForwardMeeting"}]}, "ItemIds": [id_json(id)]})).await?;
    if v.pointer("/Body/ResponseMessages/Items/0/Items/0/DoNotForwardMeeting") == Some(&json!(true)) {
        cal.extra.insert("do_not_forward".into(), json!(true));
    }
    let internal = || ("ErrorInternalServerError".to_owned(), "An internal server error occurred. Try again later.".to_owned());
    let host = ex_smtp::assist::host(&r.state).await.map_err(|_| internal())?;
    let me = host.mailbox(acct.id).ok_or_else(internal)?;
    let fw = ex_assist::forward::Forward {
        forwardees,
        notes: body["Notes"]["Value"].as_str().filter(|n| !n.is_empty()).map(|n| (n.to_owned(), body["Notes"]["BodyType"].as_str() == Some("HTML"))),
        importance: body["Importance"].as_str().and_then(|i| match i {
            "Low" => Some(0),
            "Normal" => Some(1),
            "High" => Some(2),
            _ => None,
        }),
        ..Default::default()
    };
    ex_assist::forward::forward_meeting(&host, &me, &cal, &fw).await.map_err(|e| match e {
        ex_assist::Error::Invalid(code, text) => (code.to_owned(), text),
        ex_assist::Error::Store(_) => internal(),
        other => {
            tracing::info!(error = %other, "meeting forward not sent");
            ("ErrorInvalidRecipients".to_owned(), "At least one recipient isn't valid.".to_owned())
        }
    })
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn send_mode_follows_the_force_send_group() {
        let f = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(send_mode(&f(&["Start", "End"]), false), "SendToAllAndSaveCopy");
        assert_eq!(send_mode(&f(&["RequiredAttendees"]), false), "SendToChangedAndSaveCopy");
        assert_eq!(send_mode(&f(&["RequiredAttendees", "Subject"]), false), "SendToAllAndSaveCopy");
        assert_eq!(send_mode(&f(&["ReminderIsSet", "Categories"]), false), "SendToNone");
        assert_eq!(send_mode(&f(&["Categories"]), true), "SendToAllAndSaveCopy");
    }
}
