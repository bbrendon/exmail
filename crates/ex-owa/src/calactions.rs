//! The calendar actions of OWA that are no EWS operation: the folder configuration, the sharing queries, the holiday and birthday
//! calendars, the calendar feeds and the reminder pop-up's actions (`PerformReminderAction`).
//!
//! Sources (`Microsoft.Exchange.Services.Wcf`): `GetCalendarFolderConfiguration`, `GetCalendarSharingRecipientInfo(Command)`,
//! `GetCalendarSharingPermissions(Command)`, `GetBirthdayCalendarView`, `GetHolidayCalendars`, `GetCalendarFeeds(Command)`,
//! `RemoveBirthdayEventCommand`, `UpdateBirthdayEventCommand`; `Microsoft.Exchange.Entities.BirthdayCalendar`
//! (`GetBirthdayCalendarView`, `RemoveBirthdayEvent`, `UpdateBirthdayEvent`); `Microsoft.Exchange.Services.Core.PerformReminderAction`.
//! Answers are the lab's shapes; where exmail has no such feature (calendar sharing, feeds) the answer is the lab's empty one.

use crate::{Req, actions::Answer, calendar, service};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use ex_pim::CalendarItem;
use ex_store::{Account, Flags, Item};
use serde_json::{Map, Value, json};

const HOLIDAYS: &str = include_str!("data/holiday_calendars.json");

fn header() -> Value {
    json!({"ServerVersionInfo": calendar::server_version_info()})
}

fn invalid() -> Answer {
    Answer::Fault("ErrorInvalidRequestException", "The request is invalid.")
}

/// An `ItemId` or `FolderId` of the request (with or without a `__type`).
fn id_of(v: &Value) -> Option<&str> {
    v.get("Id").and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// `GetCalendarFolderConfiguration`: the calendar folder's id and rights and the master category list.
pub async fn get_calendar_folder_configuration(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(id) = id_of(&req["request"]["FolderId"]) else { return invalid() };
    // A store id, or a named folder of a mailbox (the client asks for `calendar` of the mailbox that
    // "Add shared folder" added).
    let named = req["request"]["FolderId"]["__type"].as_str().is_some_and(|t| t.starts_with("DistinguishedFolderId"));
    let folder = if named { req["request"]["FolderId"].clone() } else { json!({"__type": "FolderId:#Exchange", "Id": id}) };
    let get = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": {
        "FolderShape": {"BaseShape": "IdOnly", "AdditionalProperties": [{"__type": "PropertyUri:#Exchange", "FieldURI": "EffectiveRights"}]},
        "FolderIds": [folder]}});
    let v = match service::run_ews(&r.state, acct, "GetFolder", &get).await {
        Ok(v) => v,
        Err((code, _)) if code == "ErrorInvalidIdMalformed" => return Answer::Fault("ErrorInvalidIdMalformedException", "Id is malformed."),
        Err(_) => return invalid(),
    };
    let Some(folder) = v.pointer("/Body/ResponseMessages/Items/0/Folders/0").filter(|f| f["FolderId"].is_object()) else {
        return match v.pointer("/Body/ResponseMessages/Items/0/ResponseCode").and_then(Value::as_str) {
            Some("ErrorInvalidIdMalformed") => Answer::Fault("ErrorInvalidIdMalformedException", "Id is malformed."),
            _ => invalid(),
        };
    };
    let cfg = crate::boot::owa_user_configuration(&r.state, acct, false).await;
    let rights = &folder["EffectiveRights"];
    let right = |k: &str| rights.get(k).and_then(Value::as_bool).unwrap_or(true);
    Answer::Json(json!({
        "ErrorCode": 0, "WasSuccessful": true,
        "CalendarFolder": {
            "FolderId": {"Id": folder["FolderId"]["Id"], "ChangeKey": folder["FolderId"]["ChangeKey"]},
            "EffectiveRights": {
                "CreateAssociated": right("CreateAssociated"), "CreateContents": right("CreateContents"), "CreateHierarchy": right("CreateHierarchy"),
                "Delete": right("Delete"), "Modify": right("Modify"), "Read": right("Read"), "ViewPrivateItems": right("ViewPrivateItems")}},
        "MasterList": {
            "DefaultList": [
                {"Name": "Red category", "Color": 0}, {"Name": "Orange category", "Color": 1}, {"Name": "Yellow category", "Color": 3},
                {"Name": "Green category", "Color": 4}, {"Name": "Blue category", "Color": 7}, {"Name": "Purple category", "Color": 8}],
            "MasterList": cfg["MasterCategoryList"]["MasterList"]}}))
}

/// `GetCalendarSharingRecipientInfo`: what each address can be offered when the calendar is shared with it. A recipient of this
/// organization may be given every detail level (`CalendarSharingRecipientInfo`); other addresses are unknown recipients.
pub async fn get_calendar_sharing_recipient_info(r: &Req, _acct: &Account, req: &Value) -> Answer {
    let w = &req["request"];
    let Some(list) = w["EmailAddresses"].as_array().filter(|l| !l.is_empty()) else { return invalid() };
    let with_calendar = id_of(&w["CalendarId"]).is_some();
    let mut recipients = Vec::new();
    for a in list {
        let Some(address) = a.as_str().filter(|s| s.contains('@') && !s.starts_with('@') && !s.ends_with('@') && !s.contains(' ')) else { return invalid() };
        let local = r.state.store.account_by_address(&address.to_ascii_lowercase()).await.ok().flatten();
        recipients.push(match local {
            Some(o) => json!({
                "AllowedDetailLevels": if with_calendar { json!(["AvailabilityOnly", "LimitedDetails", "FullDetails", "Editor", "Delegate"]) } else { json!(["FullDetails", "Editor"]) },
                "CurrentDetailLevel": "FullDetails",
                "EmailAddress": {"Name": o.display_name, "EmailAddress": o.primary_address, "RoutingType": "SMTP", "MailboxType": "Mailbox"},
                "HandlerType": "Internal", "IsInsideOrganization": true, "IsSharingWithThisRecipientDisabled": false}),
            None => json!({
                "AllowedDetailLevels": null, "CurrentDetailLevel": null,
                "EmailAddress": {"Name": address, "EmailAddress": address, "RoutingType": "SMTP", "MailboxType": "Unknown"},
                "HandlerType": null, "IsInsideOrganization": false, "IsSharingWithThisRecipientDisabled": false}),
        });
    }
    Answer::Json(json!({"ErrorCode": 0, "WasSuccessful": true, "CalendarId": null, "Recipients": recipients}))
}

/// `GetCalendarSharingPermissions`: who the calendar is shared with, from the folder's permission table
/// (`calsharing.rs`).
pub async fn get_calendar_sharing_permissions(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(id) = id_of(&req["request"]["CalendarId"]) else { return invalid() };
    crate::calsharing::get_permissions(r, acct, id).await
}

/// `ObjectClass.BirthdayCalendarFolder` / `DefaultFoldersCatalog` (`DefaultFolderType.BirthdayCalendar`): the hidden
/// Birthdays calendar the Birthday Assistant keeps in step with the contacts.
const BIRTHDAY_FOLDER_CLASS: &str = "IPF.Appointment.Birthday";
/// `CalendarItemBaseSchema.BirthdayContactId`, `BirthdayContactPersonId`, `Birthday`,
/// `BirthdayContactAttributionDisplayName` and `IsBirthdayContactWritable`: the item properties the assistant stores on
/// the birthday events (see `ex-assist` `birthday.rs`).
const MARK_CONTACT: &str = "BirthdayContactId";
const MARK_PERSON: &str = "BirthdayPersonId";
const MARK_BIRTHDAY: &str = "Birthday";
const MARK_ATTRIBUTION: &str = "BirthdayContactAttributionDisplayName";
const MARK_WRITABLE: &str = "IsBirthdayContactWritable";
/// `ContactSchema.NotInBirthdayCalendar`: set by `RemoveContactFromBirthdayCalendar`.
const CONTACT_HIDE: &str = "NotInBirthdayCalendar";
/// `DefaultReminderId.Value`, the id of the single popup reminder of an item (`IsPopupReminderSetRule`).
const DEFAULT_REMINDER_ID: &str = "5faab62c-b27d-4d7d-83c0-e45a3ab83cf9";

fn birthday_view(events: Vec<Value>) -> Answer {
    Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "BirthdayEvents": events}}))
}

/// `GetBirthdayCalendarView`: the occurrences of the Birthday Assistant's events in a range. Exchange reads them
/// from the Birthdays calendar with a calendar view (`BirthdayEventDataProvider.GetBirthdayCalendarView`), converts
/// each row with `BirthdayEventConverter` and drops the items without a `Birthday` property. The range is a
/// `CalendarPageView`: an offset-less time is wall clock of the request's time zone, and a range that starts after it
/// ends fails (`GetBirthdayCalendarView` constructor: `ArgumentException`). A mailbox without the Birthdays calendar
/// answers an empty list (`ParentFolderId == null`).
pub async fn get_birthday_calendar_view(r: &Req, acct: &Account, req: &Value) -> Answer {
    let b = &req["Body"];
    let (Some(start), Some(end)) = (b["StartRange"].as_str(), b["EndRange"].as_str()) else {
        return calendar::fault();
    };
    // `CalendarPageView.StartDateEx`/`EndDateEx`: `DateTime.Parse` then `ExDateTime(RequestTimeZone, ...)` for a time
    // without an offset.
    let zone = calendar::request_zone(req);
    let (Some(start), Some(end)) = (parse_time_in(Some(&zone), start), parse_time_in(Some(&zone), end)) else {
        return calendar::fault();
    };
    if start > end {
        return calendar::fault();
    }
    let folders = r.state.store.folders(acct.id).await.unwrap_or_default();
    let Some(folder) = folders.iter().find(|f| f.folder_class.eq_ignore_ascii_case(BIRTHDAY_FOLDER_CLASS) && !f.deleted) else {
        return birthday_view(Vec::new());
    };
    let items = r.state.store.items(acct.id, folder.id).await.unwrap_or_default();
    let ids = ex_ews::EwsIds::new(acct);
    let mut rows: Vec<(DateTime<Utc>, i64, Value)> = Vec::new();
    for item in items {
        if item.flags.contains(Flags::ASSOCIATED) || !calendar_class(&item.item_class) {
            continue;
        }
        // `ReadQueryResults(...).Where(b => b.Birthday != default(ExDateTime))`: only the assistant's events (the default
        // `ExDateTime` is 1601-01-01).
        match birthday_marker(&item) {
            Some(_) => {}
            None => continue,
        }
        let cal = CalendarItem::from_props(&item.props);
        for occ in ex_cal::expand(&cal, start, end) {
            rows.push((occ.start, item.id, birthday_event_json(&item, &ids)));
        }
    }
    // `GetCalendarView(..., sortByTime: true)`.
    rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    birthday_view(rows.into_iter().map(|(_, _, v)| v).collect())
}

/// `RemoveBirthdayEvent`: the user hides a contact's birthday. `RemoveBirthdayEvent` reads the event, then
/// `RemoveContactFromBirthdayCalendar` sets `NotInBirthdayCalendar` on the source contact; when the event has no
/// contact or the contact is gone the event itself is hard-deleted (`DeleteBirthdayEvents`). The Birthday Assistant
/// removes the event on the contact's change.
pub async fn remove_birthday_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(id) = birthday_event_id(req) else { return calendar::fault() };
    let ids = ex_ews::EwsIds::new(acct);
    let Some((item_id, _)) = ids.item_and_occurrence(id) else { return calendar::fault() };
    let Ok(item) = r.state.store.item(acct.id, item_id).await else {
        return Answer::Fault("BirthdayCalendarException", "RemoveBirthdayEvent: could not find the event.");
    };
    if !calendar_class(&item.item_class) {
        return Answer::Fault("BirthdayCalendarException", "RemoveBirthdayEvent: could not find the event.");
    }
    let hidden = match contact_marker(&item) {
        Some(cid) => match r.state.store.item(acct.id, cid).await {
            Ok(contact) if contact.item_class.to_ascii_lowercase().starts_with("ipm.contact") => {
                let mut props = contact.props.clone();
                match props.as_object_mut() {
                    Some(o) => o.insert(CONTACT_HIDE.into(), json!(true)),
                    None => None,
                };
                r.state.store.update_props(acct.id, contact.id, &contact.subject, &props).await.is_ok()
            }
            _ => false,
        },
        None => false,
    };
    if !hidden {
        // `DeleteBirthdayEvents`: `DeleteItemFlags.HardDelete`.
        let _ = r.state.store.purge_item(acct.id, item_id).await;
    }
    Answer::Json(json!({"WasSuccessful": true, "ErrorCode": 0}))
}

/// `GetBirthdayEvent`: one event of the Birthdays calendar as `BirthdayEvent` (`BirthdayEventConverter.Convert`). An id that is
/// no birthday event is the item-not-found error of the response message.
pub async fn get_birthday_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    let id = [&req["CalendarItemId"], &req["request"]["CalendarItemId"], &req["Body"]["CalendarItemId"]].into_iter().find_map(id_of);
    let not_found = || {
        Answer::Json(json!({"Header": header(), "Body": {"MessageText": "The specified object was not found in the store.", "ResponseCode": "ErrorItemNotFound",
            "ResponseClass": "Error", "DescriptiveLinkKey": 0, "MessageXml": null, "BirthdayEvent": null}}))
    };
    let ids = ex_ews::EwsIds::new(acct);
    let Some((item_id, _)) = id.and_then(|i| ids.item_and_occurrence(i)) else { return not_found() };
    match r.state.store.item(acct.id, item_id).await {
        Ok(item) if calendar_class(&item.item_class) && birthday_marker(&item).is_some() => {
            Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "BirthdayEvent": birthday_event_json(&item, &ids)}}))
        }
        _ => not_found(),
    }
}

/// `UpdateBirthdayEvent`: the popup reminder settings, the email reminders and, when given, the contact's birthday.
/// `UpdateBirthdayEvent.OnExecute` builds an entity from the request, updates the item (`ReminderIsSet` and
/// `ReminderMinutesBeforeStart` through `IsPopupReminderSetRule`/`ReminderMinutesBeforeStartRule`) and then writes the
/// birthday to the contact (`UpdateBirthdayContact`, normalised to midnight UTC). Both are preserved by the Birthday
/// Assistant (`UpdateBirthdayEventForContact` keeps the existing reminder, the contact's birthday feeds the event).
pub async fn update_birthday_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    let b = &req["Body"];
    let Some(id) = id_of(&b["Id"]) else { return calendar::fault() };
    let ids = ex_ews::EwsIds::new(acct);
    let Some((item_id, _)) = ids.item_and_occurrence(id) else { return calendar::fault() };
    let Ok(item) = r.state.store.item(acct.id, item_id).await else {
        return Answer::Fault("BirthdayCalendarException", "UpdateBirthdayEvent: could not find the event.");
    };
    if !calendar_class(&item.item_class) {
        return Answer::Fault("BirthdayCalendarException", "UpdateBirthdayEvent: could not find the event.");
    }
    let mut cal = CalendarItem::from_props(&item.props);
    // `PopupReminderSettingsConverter.ConvertBack` then `IsPopupReminderSetRule`/`ReminderMinutesBeforeStartRule`: the
    // rule reads the first setting. exmail holds "no reminder" as no minutes (EWS and the reminder pane read it that way).
    if let Some(first) = b["PopupReminderSettings"].as_array().and_then(|a| a.first()) {
        if first["IsReminderSet"].as_bool() == Some(false) {
            cal.reminder_minutes = None;
        } else {
            if first["IsReminderSet"].as_bool() == Some(true) && cal.reminder_minutes.is_none() {
                cal.reminder_minutes = Some(15); // `CalendarItemBase.ReminderMinutesBeforeStart` default.
            }
            if let Some(m) = first["ReminderMinutesBeforeStart"].as_u64().filter(|m| *m <= u32::MAX as u64) {
                cal.reminder_minutes = Some(m as u32);
            }
        }
    }
    // `EmailReminderSettingsRule.FromRightToLeftType`: the event-time inbox reminders of the item.
    if let Some(list) = b["EmailReminderSettings"].as_array().filter(|l| !l.is_empty()) {
        cal.extra.insert("EventTimeBasedInboxReminders".into(), Value::Array(list.clone()));
    }
    let Ok(saved) = r.state.store.update_props(acct.id, item_id, &item.subject, &cal.to_props()).await else {
        return calendar::fault();
    };
    // `if (Birthday.HasValue) Scope.BirthdayContactDataProvider.UpdateBirthdayContact(Birthday.Value, birthdayEvent.ContactId)`
    // (`NormalizeBirthdayForLocalPersistence`: midnight UTC of the date).
    if let Some(s) = b["Birthday"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(birthday) = parse_birthday(s) else { return calendar::fault() };
        let Some(cid) = contact_marker(&saved) else { return calendar::fault() };
        let Ok(contact) = r.state.store.item(acct.id, cid).await else { return calendar::fault() };
        if !contact.item_class.to_ascii_lowercase().starts_with("ipm.contact") {
            return calendar::fault();
        }
        let mut props = contact.props.clone();
        if let Some(o) = props.as_object_mut() {
            o.insert("birthday".into(), json!(stamp(birthday)));
        }
        if r.state.store.update_props(acct.id, contact.id, &contact.subject, &props).await.is_err() {
            return calendar::fault();
        }
    }
    let event = birthday_event_json(&saved, &ids);
    Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "BirthdayEvent": event}}))
}

fn calendar_class(class: &str) -> bool {
    class.to_ascii_lowercase().starts_with("ipm.appointment")
}

fn contact_marker(item: &Item) -> Option<i64> {
    item.props.get(MARK_CONTACT).and_then(Value::as_str).and_then(|s| s.parse::<i64>().ok())
}

/// `CalendarItemBaseSchema.Birthday`, only when it is a real date: the default `ExDateTime` (1601-01-01) means none
/// (`ReadQueryResults` drops those rows).
fn birthday_marker(item: &Item) -> Option<&str> {
    item.props.get(MARK_BIRTHDAY).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty() && !s.starts_with("1601-01-01"))
}

/// One `BirthdayEvent` of `BirthdayEventConverter.Convert`: the event id, the source contact and person ids, the
/// birthday, attribution and writability, the popup reminder (`IsPopupReminderSetRule` +
/// `ReminderMinutesBeforeStartRule` + `PopupReminderSettingsConverter`) and the email reminders.
fn birthday_event_json(item: &Item, ids: &ex_ews::EwsIds) -> Value {
    let mut o = Map::new();
    o.insert("Name".into(), json!(item.subject));
    o.insert("ContactId".into(), contact_id_json(contact_marker(item), ids));
    o.insert("PersonId".into(), person_id_json(item.props.get(MARK_PERSON).and_then(Value::as_str), ids));
    if let Some(b) = birthday_marker(item) {
        o.insert("Birthday".into(), json!(b));
    }
    o.insert("Attribution".into(), json!(item.props.get(MARK_ATTRIBUTION).and_then(Value::as_str).unwrap_or("")));
    o.insert("IsWritable".into(), json!(item.props.get(MARK_WRITABLE).and_then(Value::as_bool).unwrap_or(false)));
    let minutes = item.props.get("reminder_minutes").and_then(Value::as_u64);
    o.insert(
        "PopupReminderSettings".into(),
        json!([{"IsReminderSet": minutes.is_some(), "ReminderMinutesBeforeStart": minutes.unwrap_or(0), "Id": DEFAULT_REMINDER_ID}]),
    );
    if let Some(list) = item.props.get("EventTimeBasedInboxReminders") {
        o.insert("EmailReminderSettings".into(), list.clone());
    }
    o.insert(
        "Id".into(),
        json!({"Id": ids.item_of(item), "ChangeKey": ids.item_change_key(item.modseq)}),
    );
    Value::Object(o)
}

/// `PersonaIdConverter.PersonaIdFromStoreId(contactId, mailboxId)`: `BirthdayContactId` is a `StoreObjectId`, so the
/// converted id has no change key.
fn contact_id_json(cid: Option<i64>, ids: &ex_ews::EwsIds) -> Value {
    match cid {
        Some(c) => json!({"Id": ids.item(c), "ChangeKey": null}),
        None => Value::Null,
    }
}

/// `PersonaIdConverter.PersonIdToEwsId(mailboxGuid, PersonId)`: the event's `BirthdayContactPersonId` (exmail stores
/// the 16 `PersonId` bytes as hex, or `item:<id>` for a contact without a person id) as the EWS persona id.
fn person_id_json(marker: Option<&str>, ids: &ex_ews::EwsIds) -> Value {
    let person = marker.and_then(|m| {
        if let Some(rest) = m.strip_prefix("item:") {
            rest.parse::<i64>().ok().map(|id| ids.person_of_item(id))
        } else {
            let bytes = (0..m.len() / 2)
                .map(|i| u8::from_str_radix(m.get(2 * i..2 * i + 2)?, 16).ok())
                .collect::<Option<Vec<u8>>>()?;
            bytes.try_into().ok()
        }
    });
    match person {
        Some(p) => json!({"Id": ids.persona(&p), "ChangeKey": null}),
        None => Value::Null,
    }
}

/// The `ItemId.Id` of a `RemoveBirthdayEvent` request. The OWA service dispatches the synchronous
/// `RemoveBirthdayEvent(ItemId contactId)` from a plain parameter object (`OwaServiceMethodDispatcher`), so the id
/// arrives under the parameter's name; the other spellings are accepted for older clients.
fn birthday_event_id(req: &Value) -> Option<&str> {
    for k in ["contactId", "ContactId", "id", "Id"] {
        if let Some(id) = id_of(&req[k]) {
            return Some(id);
        }
    }
    ["contactId", "ContactId", "id", "Id"].iter().find_map(|k| id_of(&req["Body"][*k]))
}

/// `System.DateTime.Parse(value)` of `UpdateBirthdayEventRequest.BirthdayString` (invariant-like ISO and the .NET
/// culture forms), normalised to midnight UTC like `NormalizeBirthdayForLocalPersistence`.
fn parse_birthday(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(midnight(d.date_naive()));
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d", "%m/%d/%Y %H:%M:%S", "%m/%d/%Y"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(midnight(n.date()));
        }
        if let Ok(d) = NaiveDate::parse_from_str(s, fmt) {
            return Some(midnight(d));
        }
    }
    None
}

fn midnight(date: NaiveDate) -> DateTime<Utc> {
    date.and_hms_opt(0, 0, 0).map(|n| n.and_utc()).unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// `GetHolidayCalendars`: the list of the holiday calendars of the region (the lab's list).
pub fn get_holiday_calendars() -> Answer {
    let list: Value = serde_json::from_str(HOLIDAYS).unwrap_or_else(|_| json!([]));
    Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "AvailableCalendars": list}}))
}

/// `GetCalendarFeeds`: the feeds come from an online service the server cannot reach.
pub fn calendar_feeds_unavailable() -> Answer {
    Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "ErrorCalendarFeedsUnavailable", "ResponseClass": "Error",
        "MessageText": "Unable to process calendars feeds request."}}))
}

/// `GetCalendarFeedsLanguagesAndRegions`: the same unreachable service.
pub fn calendar_feeds_languages_unavailable() -> Answer {
    Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "ErrorCalendarFeedsLanguagesAndRegionsUnavailable", "ResponseClass": "Error",
        "MessageText": "Unable to process calendars feeds request."}}))
}

/// `ExDateTimeConverter.ParseTimeZoneRelated`: a time with an offset (or `Z`) is exact, one without is a wall-clock time of
/// `zone` (the item's `StartTimeZone`; the session's, the server's time zone, without one).
fn parse_time_in(zone: Option<&ex_cal::Zone>, s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    let n = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
    match zone {
        Some(z) => Some(z.local_to_utc(n)),
        None => {
            use chrono::TimeZone;
            chrono::Local.from_local_datetime(&n).single().map(|d| d.with_timezone(&Utc))
        }
    }
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// `PerformReminderAction`: dismisses or snoozes the reminders of appointments. An item without id or change key is skipped; an item
/// that cannot be changed is answered with the id of the request.
// Of an occurrence the series' reminder is
// changed (`Reminder.Dismiss(originalStart)` moves its next time past the occurrence, `Snooze` sets it); a series itself is refused.
pub async fn perform_reminder_action(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(actions) = req["Body"]["ReminderItemActions"].as_array().filter(|a| !a.is_empty()) else {
        return Answer::Fault("ErrorInternalServerErrorException", "An internal server error occurred. The operation failed.");
    };
    let ids = ex_ews::EwsIds::new(acct);
    let mut done = Vec::new();
    for a in actions {
        let (Some(id), Some(key)) = (id_of(&a["ItemId"]), a["ItemId"]["ChangeKey"].as_str().filter(|s| !s.is_empty())) else { continue };
        // `ActionType` is the enum's number (0 dismiss, 1 snooze). The new time is wall-clock in the item's time zone
        // until `change_reminder` knows the item (`val3.StartTimeZone`), so it is parsed there.
        let snooze = matches!(a["ActionType"].as_i64(), Some(1)) || a["ActionType"].as_str() == Some("Snooze");
        let new_time = a["NewReminderTime"].as_str();
        let answered = match change_reminder(r, acct, &ids, id, snooze, new_time).await {
            Some(done_id) => done_id,
            None => json!({"Id": id, "ChangeKey": key}),
        };
        done.push(answered);
    }
    Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "ItemIds": done}}))
}

/// Changes the reminder; the id and change key of the item that was saved, `None` when nothing could be changed.
async fn change_reminder(r: &Req, acct: &Account, ids: &ex_ews::EwsIds, id: &str, snooze: bool, new_time: Option<&str>) -> Option<Value> {
    let (item_id, occurrence) = ids.item_and_occurrence(id)?;
    let item = r.state.store.item(acct.id, item_id).await.ok()?;
    if !item.item_class.starts_with("IPM.Appointment") {
        return None;
    }
    let mut props = item.props.clone();
    let recurring = props.get("recurrence").is_some_and(Value::is_object);
    // A series is refused (`ArgumentException`); an occurrence changes its series.
    if recurring && occurrence.is_none() {
        return None;
    }
    // The exact instant is then stored (`Reminder.Snooze`).
    let zone = ["timezone", "StartTimeZone"]
        .iter()
        .find_map(|k| props.get(*k).and_then(Value::as_str).filter(|z| !z.is_empty()))
        .and_then(ex_cal::Zone::resolve);
    let new_time = new_time.and_then(|s| parse_time_in(zone.as_ref(), s));
    let map = props.as_object_mut()?;
    let minutes = map.get("reminder_minutes").and_then(Value::as_i64);
    if let Some(start) = occurrence {
        // The next time of the series' reminder: a snooze sets it, `Reminder.Dismiss(originalStart)` moves it past this
        // occurrence's reminder (here: one second after it, the next occurrence being later).
        let next = if snooze {
            new_time?
        } else {
            DateTime::from_timestamp(start, 0)? - Duration::minutes(minutes?) + Duration::seconds(1)
        };
        map.insert("ReminderNextTime".into(), json!(stamp(next)));
    } else if snooze {
        // `Reminder.Snooze(now, newTime)`: a snooze without a valid time fails and leaves the item alone.
        map.remove("ReminderDismissed");
        map.insert("ReminderSnoozedTo".into(), json!(stamp(new_time?)));
    } else {
        map.remove("ReminderSnoozedTo");
        map.insert("ReminderDismissed".into(), json!(true));
    }
    let saved = r.state.store.update_props(acct.id, item_id, &item.subject, &props).await.ok()?;
    Some(json!({"Id": ids.item_of(&saved), "ChangeKey": ids.item_change_key(saved.modseq)}))
}

/// Finds the Birthdays calendar of a mailbox (hidden or not).
async fn birthday_folder(r: &Req, acct: &Account) -> Option<ex_store::Folder> {
    let all = r.state.store.folders_all(acct.id).await.ok()?;
    all.into_iter().find(|f| f.folder_class.eq_ignore_ascii_case(BIRTHDAY_FOLDER_CLASS) && !f.deleted)
}

/// `EnableBirthdayCalendar`: `BirthdayCalendar.EnableBirthdayCalendar` creates the Birthdays default folder when the mailbox has none
/// and otherwise un-hides it; the answer names the folder and its calendar group entry (`CalendarGroupEntry` of "My Calendars" or the
/// group the provisioning puts it in), and the assistant fills the folder from the contacts.
pub async fn enable_birthday_calendar(r: &Req, acct: &Account) -> Answer {
    use crate::calgroups::{answer, folder_id_json, item_id_json};
    let failed = || answer(false, 10, vec![("NewCalendarEntryId", Value::Null), ("NewFolderId", Value::Null)]);
    let folder = match birthday_folder(r, acct).await {
        Some(f) => {
            if f.hidden && r.state.store.set_folder_hidden(acct.id, f.id, false).await.is_err() {
                return failed();
            }
            f
        }
        None => {
            let Ok(root) = r.state.store.folder_by_role(acct.id, ex_store::FolderRole::MsgFolderRoot).await else { return failed() };
            match r.state.store.create_folder(acct.id, root.id, "Birthdays", BIRTHDAY_FOLDER_CLASS).await {
                Ok(f) => f,
                Err(_) => match birthday_folder(r, acct).await {
                    Some(f) => f,
                    None => return failed(),
                },
            }
        }
    };
    let Ok(folder) = r.state.store.folder(acct.id, folder.id).await else { return failed() };
    // The folder appears in the Birthdays folder's calendar group entry (`CalendarGroupEntry.Create` / `BindFromCalendarFolder`).
    let Some(groups) = crate::calgroups::provision(&r.state, acct).await else { return failed() };
    let ids = ex_ews::EwsIds::new(acct);
    let entry = groups.iter().flat_map(|g| g.entries.iter()).find(|n| n.folder_row() == Some(folder.id));
    let Some(entry) = entry else { return failed() };
    let _ = ex_assist::birthday::sync_account(&r.state.store, acct.id).await;
    answer(true, 0, vec![("NewCalendarEntryId", item_id_json(&ids, entry)), ("NewFolderId", folder_id_json(&ids, &folder))])
}

/// `DisableBirthdayCalendar`: `BirthdayCalendar.DisableBirthdayCalendar` hides the Birthdays folder (nothing happens when the mailbox
/// has none); its events and the assistant stay.
pub async fn disable_birthday_calendar(r: &Req, acct: &Account) -> Answer {
    if let Some(f) = birthday_folder(r, acct).await
        && !f.hidden
        && r.state.store.set_folder_hidden(acct.id, f.id, true).await.is_err()
    {
        return crate::calgroups::answer(false, 10, vec![]);
    }
    crate::calgroups::answer(true, 0, vec![])
}

/// `CreateBirthdayEvent`: a contact with the given names and birthday is created (`BirthdayContactDataProvider.CreateBirthdayContact`,
/// attribution "Outlook", writable) and its event in the Birthdays calendar (`CreateBirthdayEventForContact`: one popup reminder
/// 1080 minutes before the start unless the request has settings). At least one name part is required. The display name is
/// "given middle surname", surname first in the CJK cultures.
pub async fn create_birthday_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    let b = if req.get("Body").is_some_and(Value::is_object) { &req["Body"] } else { req };
    let Some(birthday) = b["Birthday"].as_str().and_then(parse_birthday) else { return calendar::fault() };
    let name = |k: &str| b[k].as_str().map(str::to_owned);
    let (given, middle, surname) = (name("GivenName"), name("MiddleName"), name("Surname"));
    if given.is_none() && middle.is_none() && surname.is_none() {
        return Answer::Fault("ArgumentException", "Birthday event requires at least one of the contact's name components");
    }
    let Some(folder) = birthday_folder(r, acct).await.filter(|f| !f.hidden) else {
        return Answer::Fault("BirthdayCalendarException", "CreateBirthdayEvent: the Birthdays calendar does not exist.");
    };
    let culture = crate::regional::load(&r.state, acct).await.culture_or_default().to_owned();
    let cjk = ["ja-JP", "ko-KR", "zh-CN", "zh-HK", "zh-MO", "zh-SG", "zh-TW"].iter().any(|c| c.eq_ignore_ascii_case(&culture));
    let first = [given.clone().unwrap_or_default(), middle.clone().unwrap_or_default()].join(" ").trim().to_owned();
    let last = surname.clone().unwrap_or_default();
    let display = if cjk { [last.as_str(), first.as_str()].join(" ") } else { [first.as_str(), last.as_str()].join(" ") }.trim().to_owned();
    let contact = ex_pim::Contact {
        given_name: given.unwrap_or_default(),
        middle_name: middle.unwrap_or_default(),
        surname: last,
        display_name: display.clone(),
        birthday: Some(birthday),
        ..Default::default()
    };
    let Ok(contacts) = r.state.store.folder_by_role(acct.id, ex_store::FolderRole::Contacts).await else { return calendar::fault() };
    let Ok(created) = r
        .state
        .store
        .create_item(acct.id, contacts.id, ex_store::NewItem { item_class: "IPM.Contact".into(), subject: display, props: contact.to_props(), flags: Default::default(), keywords: Vec::new() })
        .await
    else {
        return calendar::fault();
    };
    // The assistant reacts to the new contact: its event is the one the contact id points at.
    let _ = ex_assist::birthday::sync_account(&r.state.store, acct.id).await;
    let events = r.state.store.items(acct.id, folder.id).await.unwrap_or_default();
    let Some(event) = events.into_iter().find(|e| contact_marker(e) == Some(created.id)) else {
        return Answer::Fault("BirthdayCalendarException", "CreateBirthdayEvent: the event was not created.");
    };
    let mut cal = CalendarItem::from_props(&event.props);
    if let Some(first) = b["PopupReminderSettings"].as_array().and_then(|a| a.first()) {
        if first["IsReminderSet"].as_bool() == Some(false) {
            cal.reminder_minutes = None;
        } else if let Some(m) = first["ReminderMinutesBeforeStart"].as_u64().filter(|m| *m <= u32::MAX as u64) {
            cal.reminder_minutes = Some(m as u32);
        }
    }
    if let Some(list) = b["EmailReminderSettings"].as_array().filter(|l| !l.is_empty()) {
        cal.extra.insert("EventTimeBasedInboxReminders".into(), Value::Array(list.clone()));
    }
    let saved = r.state.store.update_props(acct.id, event.id, &event.subject, &cal.to_props()).await.unwrap_or(event);
    let ids = ex_ews::EwsIds::new(acct);
    Answer::Json(json!({"Header": header(), "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "BirthdayEvent": birthday_event_json(&saved, &ids)}}))
}
