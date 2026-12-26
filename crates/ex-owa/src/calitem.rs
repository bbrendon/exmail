//! Opening an appointment: `GetCalendarEvent` and the calendar named shapes (`FullCalendarItem`, `PartialCalendarItem`) of `GetItem`.
//!
//! `GetCalendarEvent` (`Microsoft.Exchange.Services.Wcf.GetCalendarEvent`) reads the event of each id (`EntitiesHelper.GetEvent`, an
//! occurrence of a series expanded by its own id) and answers it as an `EwsCalendarItemType` in an `ItemInfoResponseMessage`
//! (`CalendarEventTranslator.SetPropertiesFromEntityOnEwsObject`): the members of the view's events plus the body, the received time,
//! the attendees, the attachments and the recurrence. `GetItem` with the calendar shapes of `WellKnownShapes` answers the EWS calendar
//! item with the members of the OWA schema (`FreeBusyType`, an `EnhancedLocation` for `Location`, `AppointmentState`,
//! `StartWallClock`, ...). exmail reads the item through its EWS `GetItem` and puts the members into those shapes (lab captures).

use crate::{Req, actions::Answer, calendar, service};
use calendar::{OrganizerStyle, Owner};
use chrono::{DateTime, Utc};
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// What `GetCalendarEvent` asks of the EWS item beyond the properties of the view.
const EVENT_EXTRA: &[&str] = &["Body", "DateTimeReceived", "Recurrence", "RequiredAttendees", "OptionalAttendees", "Resources", "Attachments"];

/// The extended properties of a request's shape that are read (the client asks for two).
const MAX_EXTENDED: usize = 16;

fn property_uris(names: &[&str]) -> Vec<Value> {
    names.iter().map(|p| json!({"__type": "PropertyUri:#Exchange", "FieldURI": p})).collect()
}

/// The mailboxes of this server among `addresses`: lower-case address -> (display name, primary address).
async fn local_accounts(state: &AppState, addresses: impl Iterator<Item = String>) -> HashMap<String, (String, String)> {
    let mut found = HashMap::new();
    for a in addresses {
        let a = a.to_ascii_lowercase();
        if a.is_empty() || found.contains_key(&a) {
            continue;
        }
        if let Ok(Some(other)) = state.store.account_by_address(&a).await {
            found.insert(a, (other.display_name.clone(), other.primary_address.clone()));
        }
    }
    found
}

/// The addresses of the organizer and of every attendee of an EWS calendar item (JSON).
fn participants(it: &Value) -> Vec<String> {
    let mut v: Vec<String> = it.pointer("/Organizer/Mailbox/EmailAddress").and_then(Value::as_str).map(str::to_owned).into_iter().collect();
    for k in ["RequiredAttendees", "OptionalAttendees", "Resources"] {
        for a in it[k].as_array().into_iter().flatten() {
            if let Some(e) = a.pointer("/Mailbox/EmailAddress").and_then(Value::as_str) {
                v.push(e.to_owned());
            }
        }
    }
    v
}

fn int_of(v: &Value) -> Value {
    match v {
        Value::String(s) => s.trim().parse::<i64>().map_or_else(|_| v.clone(), |n| json!(n)),
        _ => v.clone(),
    }
}

/// `Recurrence` of the EWS XML shape (`{DailyRecurrence: {...}, NumberedRecurrence: {...}}`) as the data contract of OWA's JSON
/// (`RecurrencePattern` and `RecurrenceRange`, each typed). `event`: `GetCalendarEvent` writes a range's dates as date and time.
pub(crate) fn recurrence_json(rec: &Value, event: bool) -> Value {
    let (mut pattern, mut range) = (None, None);
    for (k, v) in rec.as_object().into_iter().flatten() {
        let mut o = Map::new();
        // A choice member may arrive as a one-element array.
        let v = v.as_array().and_then(|a| a.first()).unwrap_or(v);
        for (f, x) in v.as_object().into_iter().flatten() {
            let x = match f.as_str() {
                "Interval" | "DayOfMonth" | "NumberOfOccurrences" => int_of(x),
                "StartDate" | "EndDate" if event => match x.as_str() {
                    Some(s) if s.len() == 11 && s.ends_with('Z') => json!(format!("{}T00:00:00Z", &s[..10])),
                    _ => x.clone(),
                },
                _ => x.clone(),
            };
            o.insert(f.clone(), x);
        }
        o.insert("__type".into(), json!(format!("{k}:#Exchange")));
        if matches!(k.as_str(), "NoEndRecurrence" | "EndDateRecurrence" | "NumberedRecurrence") {
            range = Some(Value::Object(o));
        } else {
            pattern = Some(Value::Object(o));
        }
    }
    json!({"RecurrencePattern": pattern.unwrap_or(Value::Null), "RecurrenceRange": range.unwrap_or(Value::Null)})
}

/// An attendee of the EWS item as OWA writes it. `style`: the `Event` form (no `MailboxType`) or the `Item` form of `GetItem`.
fn attendee_json(a: &Value, accounts: &HashMap<String, (String, String)>, owner: &Owner, event: bool) -> Value {
    let address = a.pointer("/Mailbox/EmailAddress").and_then(Value::as_str).unwrap_or("");
    let name = a.pointer("/Mailbox/Name").and_then(Value::as_str).unwrap_or("");
    let response = match a["ResponseType"].as_str() {
        // Lab: an attendee that has not answered is `Unknown`.
        None | Some("NoResponseReceived") => "Unknown",
        Some(r) => r,
    };
    json!({"Mailbox": mailbox(address, name, accounts, owner, event), "ResponseType": response})
}

/// A `Mailbox` of a participant: a mailbox of this server by its directory name and SMTP address (`MailboxType` `Mailbox` and, for another
/// user's, the empty `SipUri` of the directory object in the `GetItem` form), anyone else as given.
fn mailbox(address: &str, name: &str, accounts: &HashMap<String, (String, String)>, owner: &Owner, event: bool) -> Value {
    let mut m = Map::new();
    match accounts.get(&address.to_ascii_lowercase()) {
        Some((display, primary)) => {
            m.insert("Name".into(), json!(display));
            m.insert("EmailAddress".into(), json!(primary));
            if !event {
                m.insert("MailboxType".into(), json!("Mailbox"));
                if !primary.eq_ignore_ascii_case(&owner.address) {
                    m.insert("SipUri".into(), json!(" "));
                }
            }
        }
        None => {
            m.insert("Name".into(), json!(if name.is_empty() { address } else { name }));
            m.insert("EmailAddress".into(), json!(address));
            if !event {
                m.insert("MailboxType".into(), json!("OneOff"));
            }
        }
    }
    m.insert("RoutingType".into(), json!("SMTP"));
    Value::Object(m)
}

fn attachments_json(it: &Value) -> Value {
    let list: Vec<Value> = it["Attachments"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            // The EWS JSON wraps each in its kind (`FileAttachment`); OWA's data contract is the attachment with `__type`.
            if let Some((kind, inner)) = a.as_object().and_then(|o| o.iter().next()).filter(|(k, v)| k.ends_with("Attachment") && v.is_object()) {
                let mut x = inner.clone();
                x["__type"] = json!(format!("{kind}:#Exchange"));
                x
            } else {
                // A file attachment of an appointment: no inline flags, the time of the last change (lab).
                let mut x = a.clone();
                if let Some(o) = x.as_object_mut() {
                    o.remove("IsInline");
                    o.remove("IsContactPhoto");
                    o.insert("__type".into(), json!("FileAttachment:#Exchange"));
                    if let Some(t) = it["LastModifiedTime"].as_str() {
                        o.insert("LastModifiedTime".into(), json!(t.get(..19).unwrap_or(t)));
                    }
                }
                x
            }
        })
        .collect();
    json!(list)
}

/// `CalendarEventTranslator`'s text of an appointment body in HTML: what Exchange converts a text body to
/// (`TextToHtml`: the generator and "converted from text" markers, the `PlainText` division).
fn text_to_event_html(text: &str) -> String {
    let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let lines = esc.replace("\r\n", "\n").replace('\n', "<br>\r\n");
    // Lab: an empty body is one blank.
    let lines = if lines.is_empty() { "&nbsp;".to_owned() } else { lines };
    format!(
        "<html><head><meta name=\"Generator\" content=\"Microsoft Exchange Server\">\r\n<!-- converted from text -->\r\n<style><!-- .EmailQuote {{ margin-left: 1pt; padding-left: 4pt; border-left: #800000 2px solid; }} --></style></head>\r\n<body>\r\n<font size=\"2\"><span style=\"font-size:10pt;\"><div class=\"PlainText\">{lines}</div></span></font>\r\n</body>\r\n</html>\r\n"
    )
}

/// Only when the owner is not the organizer.
fn organizer_as_attendee(it: &mut Value, owner_address: &str) {
    let Some(org) = it.pointer("/Organizer/Mailbox").cloned() else { return };
    let address = org["EmailAddress"].as_str().unwrap_or("");
    if address.is_empty() || address.eq_ignore_ascii_case(owner_address) || it["IsMeeting"] != true {
        return;
    }
    let listed = ["RequiredAttendees", "OptionalAttendees", "Resources"]
        .iter()
        .any(|k| it[*k].as_array().into_iter().flatten().any(|a| a.pointer("/Mailbox/EmailAddress").and_then(Value::as_str).is_some_and(|e| e.eq_ignore_ascii_case(address))));
    if listed {
        return;
    }
    let entry = json!({"Mailbox": {"Name": org["Name"], "EmailAddress": address, "RoutingType": "SMTP"}, "ResponseType": "Unknown"});
    match it.get_mut("RequiredAttendees").and_then(Value::as_array_mut) {
        Some(list) => list.insert(0, entry),
        None => it["RequiredAttendees"] = json!([entry]),
    }
}

/// One EWS calendar item as the event `GetCalendarEvent` answers.
fn event_from_row(it: &Value, zone: &ex_cal::Zone, owner: &Owner, accounts: &HashMap<String, (String, String)>, html: bool) -> Value {
    let mut v = calendar::event_item(it, zone, owner, accounts, OrganizerStyle::Smtp);
    let Some(o) = v.as_object_mut() else { return v };
    // An organizer that is not a mailbox of this server: as the EWS item has it, without a mailbox type.
    if let Some(m) = o.get_mut("Organizer").and_then(|x| x.get_mut("Mailbox")).and_then(Value::as_object_mut) {
        m.remove("MailboxType");
        m.remove("SipUri");
        m.entry("RoutingType").or_insert(json!("SMTP"));
        if let Some(e) = m.get("EmailAddress").and_then(Value::as_str).filter(|e| accounts.contains_key(&e.to_ascii_lowercase())) {
            let (name, primary) = accounts[&e.to_ascii_lowercase()].clone();
            m.insert("Name".into(), json!(name));
            m.insert("EmailAddress".into(), json!(primary));
        }
    }
    let location = it["Location"].as_str().unwrap_or("");
    if location.is_empty() {
        o.insert("Locations".into(), json!([]));
    }
    // Body: as stored, or converted to the requested type (a text body in HTML is Exchange's text conversion).
    let stored_html = it.pointer("/Body/BodyType").and_then(Value::as_str) == Some("HTML");
    let text = it.pointer("/Body/Value").and_then(Value::as_str).unwrap_or("");
    let (kind, value) = match (html, stored_html) {
        (true, false) => ("HTML", text_to_event_html(text)),
        (false, true) => ("Text", text.to_owned()),
        (true, true) => ("HTML", text.to_owned()),
        (false, false) => ("Text", text.to_owned()),
    };
    o.insert("Body".into(), json!({"BodyType": kind, "IsTruncated": false, "Value": value}));
    o.insert("DateTimeReceived".into(), it["DateTimeReceived"].clone());
    if it["ExtendedProperty"].is_array() {
        o.insert("ExtendedProperty".into(), it["ExtendedProperty"].clone());
    }
    if let Some(uid) = it["UID"].as_str().filter(|u| !u.is_empty()) {
        o.insert("UID".into(), json!(uid));
    }
    o.insert("EntityDocument".into(), json!(""));
    o.insert("IsMeetingPollEvent".into(), json!(false));
    o.insert("MentionsEx".into(), json!([]));
    o.insert("SuggestionCategory".into(), json!(0));
    o.insert("TailoredXpEntities".into(), json!(""));
    o.insert("Attachments".into(), attachments_json(it));
    for k in ["RequiredAttendees", "OptionalAttendees", "Resources"] {
        let list: Vec<Value> = it[k].as_array().into_iter().flatten().map(|a| attendee_json(a, accounts, owner, true)).collect();
        o.insert(k.into(), json!(list));
    }
    if it["Recurrence"].is_object() {
        o.insert("Recurrence".into(), recurrence_json(&it["Recurrence"], true));
    }
    o.insert("__type".into(), json!("CalendarItem:#Exchange"));
    v
}

/// `GetCalendarEvent`: `Body` of the request is `EventIds` and an optional `ItemShape` (`BodyType`).
pub async fn get_calendar_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    let body = &req["Body"];
    let ids: Vec<Value> = body["EventIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| match i.get("OccurrenceId").and_then(Value::as_str) {
            Some(id) => Some(json!({"__type": "RecurringMasterItemId:#Exchange", "OccurrenceId": id})),
            None => i.get("Id").and_then(Value::as_str).map(|id| json!({"__type": "ItemId:#Exchange", "Id": id})),
        })
        .collect();
    if ids.is_empty() {
        return calendar::fault();
    }
    let html = !matches!(body["ItemShape"]["BodyType"].as_str(), Some("Text"));
    let props: Vec<&str> = calendar::PROPERTIES.iter().copied().chain(EVENT_EXTRA.iter().copied()).collect();
    // The shape's extended properties come back with the event: the client makes the subject of a forward from
    // `PidTagNormalizedSubject` (0x0E1D).
    let mut shape = property_uris(&props);
    shape.extend(
        body["ItemShape"]["AdditionalProperties"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["__type"].as_str().is_some_and(|t| t.starts_with("ExtendedPropertyUri")))
            .take(MAX_EXTENDED)
            .cloned(),
    );
    let get = json!({"Header": req["Header"].clone(), "Body": {
        "ItemShape": {"BaseShape": "IdOnly", "BodyType": "Best", "AdditionalProperties": shape}, "ItemIds": ids}});
    let mut v = match service::run_ews(&r.state, acct, "GetItem", &get).await {
        Ok(v) => v,
        Err((code, message)) => {
            tracing::warn!(user = %acct.primary_address, %code, %message, "GetCalendarEvent: the events could not be read");
            return calendar::fault();
        }
    };
    let zone = calendar::request_zone(req);
    let owner = Owner { name: acct.display_name.clone(), address: acct.primary_address.clone() };
    let rows = v.pointer("/Body/ResponseMessages/Items").cloned().unwrap_or(Value::Null);
    let addresses: Vec<String> = rows.as_array().into_iter().flatten().flat_map(|m| m["Items"].as_array().into_iter().flatten().flat_map(participants)).collect();
    let accounts = local_accounts(&r.state, addresses.into_iter()).await;
    for m in v.pointer_mut("/Body/ResponseMessages/Items").and_then(Value::as_array_mut).into_iter().flatten() {
        for it in m.get_mut("Items").and_then(Value::as_array_mut).into_iter().flatten() {
            organizer_as_attendee(it, &owner.address);
            *it = event_from_row(it, &zone, &owner, &accounts, html);
        }
    }
    Answer::Json(v)
}

/// The calendar shapes of `GetItem` put the appointment into OWA's calendar schema (`FullCalendarItem`, `PartialCalendarItem`).
pub fn is_calendar_shape(shape: &str) -> bool {
    matches!(shape, "FullCalendarItem" | "PartialCalendarItem")
}

fn wall_clock(zone: Option<&ex_cal::Zone>, t: &Value) -> Value {
    let Some(t) = t.as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc)) else { return Value::Null };
    json!(calendar::iso_string(zone.unwrap_or(&ex_cal::Zone::utc()), t))
}

fn zone_id(it: &Value, k: &str) -> Value {
    json!(it[k]["Id"].as_str().or_else(|| it[k].as_str()).unwrap_or("UTC"))
}

/// Puts the calendar items of a `GetItem` answer into the shape of the lab (`full`: `FullCalendarItem`).
pub async fn finish_get_item(state: &AppState, acct: &Account, full: bool, body: &mut Value) {
    let addresses: Vec<String> = body
        .pointer("/ResponseMessages/Items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|m| m["Items"].as_array().into_iter().flatten().flat_map(participants))
        .collect();
    let accounts = local_accounts(state, addresses.into_iter()).await;
    let owner = Owner { name: acct.display_name.clone(), address: acct.primary_address.clone() };
    for m in body.pointer_mut("/ResponseMessages/Items").and_then(Value::as_array_mut).into_iter().flatten() {
        for it in m.get_mut("Items").and_then(Value::as_array_mut).into_iter().flatten() {
            if it["__type"] == "CalendarItem:#Exchange" {
                if full {
                    organizer_as_attendee(it, &owner.address);
                }
                item_shape(it, full, &accounts, &owner);
            }
        }
    }
}

fn item_shape(it: &mut Value, full: bool, accounts: &HashMap<String, (String, String)>, owner: &Owner) {
    let kind = it["CalendarItemType"].as_str().unwrap_or("Single").to_owned();
    let meeting = it["IsMeeting"] == true;
    // `ResponseType` of the item is the owner's answer; an appointment without an organizer is the owner's own.
    let mut response = it["MyResponseType"].as_str().unwrap_or("Unknown").to_owned();
    let organizer_address = it.pointer("/Organizer/Mailbox/EmailAddress").and_then(Value::as_str).unwrap_or("").to_owned();
    let organizer = if organizer_address.is_empty() {
        if !meeting && (response == "Unknown" || response.is_empty()) {
            response = "Organizer".into();
        }
        json!({"Mailbox": mailbox(&owner.address, &owner.name, &HashMap::from([(owner.address.to_ascii_lowercase(), (owner.name.clone(), owner.address.clone()))]), owner, false)})
    } else {
        let name = it.pointer("/Organizer/Mailbox/Name").and_then(Value::as_str).unwrap_or("");
        json!({"Mailbox": mailbox(&organizer_address, name, accounts, owner, false)})
    };
    let start_zone = calendar::item_zone(it);
    let end_zone = it["EndTimeZone"]["Id"].as_str().and_then(ex_cal::Zone::resolve);
    let is_organizer = response == "Organizer" || (meeting && organizer_address.eq_ignore_ascii_case(&owner.address));
    let received = meeting && !is_organizer;
    let cancelled = it["IsCancelled"] == true;
    let state = i32::from(meeting) | (i32::from(received) << 1) | (i32::from(cancelled) << 2);
    let location = it["Location"].as_str().unwrap_or("").to_owned();
    let start_wall = wall_clock(start_zone.as_ref(), &it["Start"]);
    let end_wall = wall_clock(end_zone.as_ref().or(start_zone.as_ref()), &it["End"]);
    let (start_id, end_id) = (zone_id(it, "StartTimeZone"), zone_id(it, "EndTimeZone"));
    let Some(o) = it.as_object_mut() else { return };
    for k in ["StartTimeZone", "EndTimeZone", "MyResponseType", "IsGroupEscalationMessage", "ReceivedOrRenewTime", "Location"] {
        o.remove(k);
    }
    if !full {
        for k in ["BlockStatus", "HasBlockedImages"] {
            o.remove(k);
        }
    }
    if let Some(b) = o.remove("LegacyFreeBusyStatus") {
        o.insert("FreeBusyType".into(), b);
    }
    o.insert("Location".into(), if location.is_empty() { calendar_location_none() } else { calendar_location(&location) });
    o.insert("Organizer".into(), organizer);
    // Lab: only the full shape asks for the response type, the wall clocks and the zone ids.
    if full {
        o.insert("ResponseType".into(), json!(response));
        o.insert("StartWallClock".into(), start_wall);
        o.insert("EndWallClock".into(), end_wall);
        o.insert("StartTimeZoneId".into(), start_id);
        o.insert("EndTimeZoneId".into(), end_id);
    }
    o.insert("IsOrganizer".into(), json!(is_organizer));
    o.insert("IsResponseRequested".into(), json!(o.get("IsResponseRequested").is_none_or(|v| *v != false)));
    o.insert("AppointmentState".into(), json!(state));
    // Lab: a master is not `IsRecurring`, its occurrences are; the series members are `IsSeriesCancelled` false.
    o.insert("IsRecurring".into(), json!(matches!(kind.as_str(), "Occurrence" | "Exception")));
    if kind != "Single" {
        o.insert("IsSeriesCancelled".into(), json!(false));
    }
    if matches!(kind.as_str(), "Occurrence" | "Exception") {
        o.insert("ItemClass".into(), json!(if kind == "Exception" { "IPM.OLE.CLASS.{00061055-0000-0000-C000-000000000046}" } else { "IPM.Appointment.Occurrence" }));
    }
    if let Some(m) = o.get("ReminderMinutesBeforeStart").map(int_of) {
        o.insert("ReminderMinutesBeforeStart".into(), m);
    }
    if full {
        o.insert("IntendedFreeBusyStatus".into(), json!(if received { "Busy" } else { "NoData" }));
        o.insert("EntityExtractionResult".into(), json!({}));
        if o.get("Recurrence").is_some_and(Value::is_object) {
            let r = recurrence_json(&o["Recurrence"], false);
            o.insert("Recurrence".into(), r);
        }
        for k in ["RequiredAttendees", "OptionalAttendees", "Resources"] {
            if let Some(list) = o.get(k).and_then(Value::as_array) {
                let list: Vec<Value> = list.iter().map(|a| attendee_json(a, accounts, owner, false)).collect();
                o.insert(k.into(), json!(list));
            }
        }
        if o.get("Attachments").is_some() {
            let a = attachments_json(&Value::Object(o.clone()));
            o.insert("Attachments".into(), a);
        }
    }
}

/// `EnhancedLocation` as the `GetItem` shapes write it (`IdType` `Unknown`, no id).
fn calendar_location(name: &str) -> Value {
    let mut l = calendar::empty_location();
    l["DisplayName"] = json!(name);
    l
}

/// The location of an appointment without one: the lab omits the display name.
fn calendar_location_none() -> Value {
    let mut l = calendar::empty_location();
    if let Some(o) = l.as_object_mut() {
        o.remove("DisplayName");
    }
    l
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The EWS XML to JSON conversion writes a choice member as a one-element array; the data contract wants its fields.
    #[test]
    fn recurrence_members_may_arrive_as_arrays() {
        let rec = json!({"DailyRecurrence": [{"Interval": "2"}], "NumberedRecurrence": {"StartDate": "2027-03-15Z", "NumberOfOccurrences": "4"}});
        let r = recurrence_json(&rec, true);
        assert_eq!(r["RecurrencePattern"], json!({"Interval": 2, "__type": "DailyRecurrence:#Exchange"}));
        assert_eq!(r["RecurrenceRange"], json!({"StartDate": "2027-03-15T00:00:00Z", "NumberOfOccurrences": 4, "__type": "NumberedRecurrence:#Exchange"}));
    }
}
