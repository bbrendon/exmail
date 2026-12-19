//! `ConvertIcsToCalendarItem` (the preview of an `.ics` attachment) and `ApplyMessageAction` (schedule, unschedule and restore of
//! a message) of OWA's `service.svc`.
//!

use crate::{Req, actions::Answer, calendar, service};
use chrono::{DateTime, Utc};
use ex_pim::CalendarItem;
use ex_store::{Account, FolderRole};
use serde_json::{Value, json};

/// `StorageLimits.CalendarMaxNumberBytesForICalImport`.
const MAX_ICS_BYTES: usize = 10_485_760;
/// Items one `ApplyMessageAction` call may name (`MessageActionManager.MaxItemsToRestore`).
const MAX_IDS: usize = 1000;

fn body_of(req: &Value) -> &Value {
    if req.get("Body").is_some_and(Value::is_object) { &req["Body"] } else { req }
}

pub(crate) fn message(typ: &str, code: &str, class: &str, text: Option<&str>, extra: Vec<(&str, Value)>) -> Value {
    let mut m = json!({"__type": format!("{typ}:#Exchange"), "MessageText": text, "ResponseCode": code, "ResponseClass": class, "DescriptiveLinkKey": 0, "MessageXml": null});
    if let Some(o) = m.as_object_mut() {
        for (k, v) in extra {
            o.insert(k.into(), v);
        }
    }
    m
}

pub(crate) fn batch(typ: &str, items: Vec<Value>) -> Answer {
    Answer::Json(json!({"Header": {"ServerVersionInfo": service::server_version_info()}, "Body": {"__type": format!("{typ}:#Exchange"), "ResponseMessages": {"Items": items}}}))
}

fn ics_error(code: &str, text: &str) -> Answer {
    batch("ConvertIcsToCalendarItemResponse", vec![message("ItemInfoResponseMessage", code, "Error", Some(text), vec![("Items", Value::Null)])])
}

fn mailbox(name: &str, email: &str) -> Value {
    json!({"Name": if name.is_empty() { email } else { name }, "EmailAddress": email, "RoutingType": "SMTP"})
}

/// The calendar item of the preview: the event as EWS shows an item that was not saved (no item id).
fn preview_item(c: &CalendarItem, zone: &ex_cal::Zone) -> Value {
    let time = |t: Option<DateTime<Utc>>| t.map(|t| Value::String(calendar::iso_string(zone, t))).unwrap_or(Value::Null);
    let attendees = |kind: ex_pim::AttendeeKind| -> Vec<Value> {
        c.attendees.iter().filter(|a| a.kind == kind).map(|a| json!({"Mailbox": mailbox(&a.name, &a.email), "ResponseType": "Unknown"})).collect()
    };
    let mut o = json!({
        "__type": "CalendarItem:#Exchange",
        "Subject": c.subject,
        "Start": time(c.start),
        "End": time(c.end),
        "IsAllDayEvent": c.all_day,
        "Location": c.location,
        "EnhancedLocation": {"DisplayName": c.location, "Annotation": "", "PostalAddress": {"LocationSource": "None", "LocationUri": "", "Latitude": null, "Longitude": null}},
        "CalendarItemType": if c.recurrence.is_some() { "RecurringMaster" } else { "Single" },
        "IsCancelled": c.is_cancelled,
        "IsMeeting": c.is_meeting,
        "Sensitivity": format!("{:?}", c.sensitivity),
        "UID": c.uid,
        "RequiredAttendees": attendees(ex_pim::AttendeeKind::Required),
        "OptionalAttendees": attendees(ex_pim::AttendeeKind::Optional),
        "Resources": attendees(ex_pim::AttendeeKind::Resource),
    });
    if let (Some(body), Some(m)) = (&c.body, o.as_object_mut()) {
        let html = body.kind == ex_pim::BodyKind::Html;
        m.insert("Body".into(), json!({"BodyType": if html { "HTML" } else { "Text" }, "IsTruncated": false, "Value": body.text}));
    }
    if let (Some(org), Some(m)) = (&c.organizer, o.as_object_mut()) {
        m.insert("Organizer".into(), json!({"Mailbox": mailbox(&org.name, &org.email)}));
    }
    o
}

/// `ConvertIcsToCalendarItem`: the `.ics` attachment is read (not empty, under the import limit) and turned into events that are
/// answered as calendar items without being saved.
pub(crate) async fn convert_ics_to_calendar_item(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(id) = body_of(req)["AttachmentId"].as_str().filter(|s| !s.is_empty()) else {
        // `ValidateRequest`: `ErrorInvalidRequestException`.
        return ics_error("ErrorInvalidRequest", "The request is invalid.");
    };
    let Ok(file) = crate::attachments::fetch(r, acct, id).await else {
        return ics_error("ErrorItemNotFound", "The specified object was not found in the store.");
    };
    if file.data.is_empty() {
        return ics_error("ErrorInvalidIcsContentLength", "The content length of the ics file is not valid.");
    }
    if file.data.len() >= MAX_ICS_BYTES {
        return ics_error("ErroriCalOverSizeLimitForImportCalendarEvent", "The iCal file is too large to import.");
    }
    let text = String::from_utf8_lossy(&file.data);
    let zone = calendar::request_zone(req);
    // `ConvertIcsToEvents` throws `UnsupportedIcalForPreviewException` for data that is not a calendar.
    let Ok(cal) = ex_cal::ical::Calendar::parse(&text) else {
        return ics_error("ErrorUnsupportedIcsForPreviewAndImport", "The iCalendar data cannot be previewed or imported.");
    };
    let imported = ex_cal::ical::items_from_calendar(&cal, &ex_cal::ical::ImportOptions::new(zone.clone(), Utc::now()));
    if imported.is_empty() {
        return ics_error("ErrorUnsupportedIcsForPreviewAndImport", "The iCalendar data cannot be previewed or imported.");
    }
    let items: Vec<Value> = imported.iter().map(|i| preview_item(&i.item, &zone)).collect();
    batch("ConvertIcsToCalendarItemResponse", vec![message("ItemInfoResponseMessage", "NoError", "Success", None, vec![("Items", Value::Array(items))])])
}

/// `ApplyMessageAction`: `Schedule` (the message leaves the Inbox for the Scheduled folder until the return time; a message that is
/// already there is only rescheduled), `Unschedule` (back to the Inbox) and `Restore` (out of Deleted Items to the default folder of
/// its class). One response message per id.
pub(crate) async fn apply_message_action(r: &Req, acct: &Account, req: &Value) -> Answer {
    let b = body_of(req);
    let Some(ids) = b["Ids"].as_array().filter(|a| !a.is_empty()) else {
        return Answer::FaultOwned("ArgumentException", "The parameter cannot be null or empty.\r\nParameter name: request.Ids".into());
    };
    let action = b["MessageAction"]["Action"].as_str().unwrap_or_default();
    let ewsids = ex_ews::EwsIds::new(acct);
    let st = &r.state.store;
    let failed = || message("ApplyMessageActionResponseMessage", "ErrorApplyMessageActionFailed", "Error", Some("The message action could not be applied."), vec![]);
    let internal = || message("ApplyMessageActionResponseMessage", "ErrorInternalServerError", "Error", Some("An internal server error occurred. Try again later."), vec![]);
    let mut out = Vec::new();
    let mut restore_targets = std::collections::HashSet::new();
    for id in ids.iter().take(MAX_IDS) {
        let Some(item_id) = id["Id"].as_str().and_then(|s| ewsids.item_store_id(s)) else {
            out.push(message("ApplyMessageActionResponseMessage", "ErrorInvalidIdMalformed", "Error", Some("Id must be non-empty."), vec![]));
            continue;
        };
        let Ok(item) = st.item(acct.id, item_id).await else {
            out.push(message("ApplyMessageActionResponseMessage", "ErrorItemNotFound", "Error", Some("The specified object was not found in the store."), vec![]));
            continue;
        };
        let role = |f: FolderRole| async move { st.folder_by_role(acct.id, f).await.ok().map(|f| f.id) };
        let moved = match action {
            "Schedule" => {
                let at = b["MessageAction"]["ScheduleReturnTime"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.with_timezone(&Utc));
                let scheduled = st.default_folder_on_demand(acct.id, "scheduled").await.ok().flatten().map(|f| f.id);
                let (Some(at), Some(scheduled)) = (at, scheduled) else {
                    out.push(failed());
                    continue;
                };
                // `InvalidScheduleActionTimeException`: the return time is in the future.
                if at <= Utc::now() || !(Some(item.folder_id) == role(FolderRole::Inbox).await || item.folder_id == scheduled) {
                    out.push(internal());
                    continue;
                }
                let mut props = item.props.clone();
                if let Some(o) = props.as_object_mut() {
                    o.insert("ReturnTime".into(), json!(at.format("%Y-%m-%dT%H:%M:%SZ").to_string()));
                }
                if st.update_props(acct.id, item.id, &item.subject, &props).await.is_err() {
                    out.push(failed());
                    continue;
                }
                if item.folder_id == scheduled { st.item(acct.id, item.id).await } else { st.move_item(acct.id, item.id, scheduled).await }
            }
            "Unschedule" => {
                let scheduled = st.default_folder_on_demand(acct.id, "scheduled").await.ok().flatten().map(|f| f.id);
                let Some(inbox) = role(FolderRole::Inbox).await else {
                    out.push(failed());
                    continue;
                };
                // `InvalidUnscheduleActionFolderException`: only a scheduled message.
                if Some(item.folder_id) != scheduled {
                    out.push(internal());
                    continue;
                }
                let mut props = item.props.clone();
                if let Some(o) = props.as_object_mut() {
                    o.remove("ReturnTime");
                }
                let _ = st.update_props(acct.id, item.id, &item.subject, &props).await;
                st.move_item(acct.id, item.id, inbox).await
            }
            "Restore" => {
                // `InvalidRestoreActionFolderException`: only from Deleted Items or Recoverable Items\Deletions.
                let dumpster = st.dumpster_folder(acct.id, ex_store::DumpsterFolder::Deletions).await.ok().map(|f| f.id);
                let deleted = role(FolderRole::DeletedItems).await;
                if Some(item.folder_id) != deleted && Some(item.folder_id) != dumpster {
                    out.push(internal());
                    continue;
                }
                let Some(dest) = restore_folder(r, acct, &item, deleted, dumpster, &restore_targets).await else {
                    out.push(failed());
                    continue;
                };
                restore_targets.insert(dest);
                st.move_item(acct.id, item.id, dest).await
            }
            _ => {
                out.push(failed());
                continue;
            }
        };
        match moved {
            Ok(m) => {
                let class = m.item_class.to_ascii_lowercase();
                let typ = if class.starts_with("ipm.appointment") {
                    "CalendarItem"
                } else if class.starts_with("ipm.contact") {
                    "Contact"
                } else if class.starts_with("ipm.task") {
                    "Task"
                } else {
                    "Message"
                };
                let it = json!({"__type": format!("{typ}:#Exchange"), "ItemId": {"__type": "ItemId:#Exchange", "Id": ewsids.item(m.id), "ChangeKey": ewsids.item_change_key(m.modseq)}});
                out.push(message("ApplyMessageActionResponseMessage", "NoError", "Success", None, vec![("Item", it)]));
            }
            Err(_) => out.push(failed()),
        }
    }
    batch("ApplyMessageActionResponse", out)
}

/// `PidTagLastActiveParentEntryId`: the folder an item was moved to Deleted Items from (set by the store's `TopMessage.Move`).
const P_LAST_ACTIVE_PARENT_ENTRY_ID: u16 = 0x348A;

/// Where `Restore` puts an item: the folder it was last active in, else the default folder of its class.
// The last active folder is used when it
// was already a target of this call, or when it still exists and its parent is neither Deleted Items nor Recoverable Items\Deletions.
async fn restore_folder(r: &Req, acct: &Account, item: &ex_store::Item, deleted: Option<i64>, dumpster: Option<i64>, targets: &std::collections::HashSet<i64>) -> Option<i64> {
    let st = &r.state.store;
    let class = item.item_class.to_ascii_lowercase();
    let role = if class.starts_with("ipm.appointment") || class.starts_with("ipm.schedule") {
        FolderRole::Calendar
    } else if class.starts_with("ipm.contact") || class.starts_with("ipm.distlist") {
        FolderRole::Contacts
    } else if class.starts_with("ipm.task") {
        FolderRole::Tasks
    } else {
        FolderRole::Inbox
    };
    let default = st.folder_by_role(acct.id, role).await.ok().map(|f| f.id);
    let Some(last) = last_active_parent(r, acct, item.id).await else { return default };
    if targets.contains(&last) {
        return Some(last);
    }
    match st.folder(acct.id, last).await {
        Ok(f) if f.parent_id.is_none_or(|p| Some(p) != deleted && Some(p) != dumpster) => Some(last),
        _ => default,
    }
}

/// The folder row of `PidTagLastActiveParentEntryId` (a 22-byte long-term id: replica GUID and 6-byte GLOBCNT), if the item has one.
async fn last_active_parent(r: &Req, acct: &Account, item_id: i64) -> Option<i64> {
    use ex_rules::{
        ids::{LongTermId, MailboxIdentity, folder_from_fid},
        props::{PropValue, Style},
        wire::Reader,
    };
    let blobs = r.state.store.item_overlay(acct.id, item_id).await.ok()?;
    let b = blobs.iter().find(|b| b.tag == (u32::from(P_LAST_ACTIVE_PARENT_ENTRY_ID) << 16 | 0x0102))?;
    let Ok(PropValue::Binary(v)) = PropValue::read(&mut Reader::new(&b.value), 0x0102, Style::Nspi) else { return None };
    if v.len() != 22 {
        return None;
    }
    let guid = uuid::Uuid::from_slice_le(&v[..16]).ok()?;
    let globcnt = v[16..].iter().fold(0u64, |a, x| (a << 8) | u64::from(*x));
    let me = MailboxIdentity::new(acct.id, &acct.primary_address, &acct.display_name, &r.state.config.hostname);
    folder_from_fid(me.id_from_long_term(&LongTermId { guid, globcnt })?)
}

/// One pass of the Scheduled Folder assistant: every message of a mailbox's Scheduled folder whose `ReturnTime` is within 60 seconds of
/// `now` goes back to the Inbox, unread, with `ReturnTime` removed and `RenewTime` set. Returns how many messages moved.
pub async fn return_due_scheduled_messages(store: &ex_store::Store, now: DateTime<Utc>) -> usize {
    let mut moved = 0;
    for acct in store.accounts().await.unwrap_or_default() {
        // No Scheduled folder (`GetDefaultFolderId(Scheduled) == null`): nothing to do, and no folder is created for it.
        let Ok(folders) = store.folders(acct.id).await else { continue };
        if !folders.iter().any(|f| f.display_name.starts_with("Scheduled")) {
            continue;
        }
        let Ok(Some(scheduled)) = store.default_folder_on_demand(acct.id, "scheduled").await else { continue };
        let Ok(inbox) = store.folder_by_role(acct.id, FolderRole::Inbox).await else { continue };
        let Ok(items) = store.items(acct.id, scheduled.id).await else { continue };
        let mut due: Vec<(DateTime<Utc>, ex_store::Item)> = items
            .into_iter()
            .filter_map(|i| {
                let at = DateTime::parse_from_rfc3339(i.props.get("ReturnTime")?.as_str()?).ok()?.with_timezone(&Utc);
                // `TotalSeconds > 60.0` ends the scan: the folder is sorted by ReturnTime.
                ((at - now).num_milliseconds() <= 60_000).then_some((at, i))
            })
            .collect();
        due.sort_by_key(|(at, _)| *at);
        for (_, item) in due {
            let Ok(m) = store.move_item(acct.id, item.id, inbox.id).await else { continue };
            let mut props = m.props.clone();
            if let Some(o) = props.as_object_mut() {
                o.remove("ReturnTime");
                o.insert("RenewTime".into(), json!(now.format("%Y-%m-%dT%H:%M:%SZ").to_string()));
            }
            let m = store.update_props(acct.id, m.id, &m.subject, &props).await.unwrap_or(m);
            let mut flags = m.flags;
            flags.0 &= !ex_store::Flags::SEEN.0;
            let _ = store.set_flags(acct.id, m.id, flags, None).await;
            moved += 1;
        }
    }
    moved
}

/// The Scheduled Folder assistant: returns due scheduled messages to the Inbox once a minute (Exchange fires a reliable timer item at the
/// next `ReturnTime`; `ScheduledItemProcessor` treats anything within 60 seconds as due). Meant to run as one task of the server.
pub async fn run_scheduled_folder(store: ex_store::Store) -> std::io::Result<()> {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        tick.tick().await;
        let n = return_due_scheduled_messages(&store, Utc::now()).await;
        if n > 0 {
            tracing::info!(messages = n, "Scheduled folder: messages returned to the Inbox");
        }
    }
}
