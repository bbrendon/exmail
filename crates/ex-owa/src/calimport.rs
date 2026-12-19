//! `ImportCalendarEvent` of OWA's `service.svc`: the events of an iCalendar file (posted as `Content`) or of an `.ics` attachment
//! (`AttachmentId`) are imported into a calendar folder (`Microsoft.Owa.Calendar.Sharing.Management.js`, `ImportCalendarEventAction`).
//!

use crate::icsmsg::message;
use crate::sharing_entity::{body_of, error, respond};
use crate::{Req, actions::Answer};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use chrono::Utc;
use ex_pim::CalendarItem;
use ex_store::{Account, Flags, FolderRole, NewItem};
use serde_json::{Value, json};
use std::collections::HashMap;

const TYPE: &str = "ImportCalendarEventResponseMessage";
/// `StorageLimits.CalendarMaxNumberBytesForICalImport`.
const MAX_BYTES: usize = 10_485_760;
/// `StorageLimits.CalendarMaxNumberVEventsForICalImport`.
const MAX_EVENTS: usize = 10_000;
/// `IcsImporter.maxICalBodyLength`.
const MAX_BODY_CHARS: usize = 5000;

fn invalid(text: &str) -> Answer {
    // `ErrorInvalidRequestException(CoreResources.IDs.*)`.
    error(TYPE, "ErrorInvalidRequest", text)
}

/// `IcsHelper.IcsSizeCheck`.
fn size_check(len: usize) -> Option<Answer> {
    if len == 0 {
        return Some(invalid("The content length of the ics file is not valid."));
    }
    if len >= MAX_BYTES {
        return Some(invalid("The iCal file is too large to import."));
    }
    None
}

/// The calendar folder an `ImportedItemFolderId` names. `Err` is the answer of the command.
async fn target_folder(r: &Req, acct: &Account, id: &Value) -> Result<ex_store::Folder, Answer> {
    let base = id.get("BaseFolderId").filter(|b| b.is_object()).unwrap_or(id);
    let distinguished = base["__type"].as_str().is_some_and(|t| t.starts_with("DistinguishedFolderId"));
    let ids = ex_ews::EwsIds::new(acct);
    let folder_id = match (distinguished, base["Id"].as_str()) {
        (true, Some(name)) => match FolderRole::parse(name) {
            Some(role) => r.state.store.folder_by_role(acct.id, role).await.ok().map(|f| f.id),
            None => None,
        },
        (false, Some(s)) if !s.is_empty() => ids.folder_store_id(s),
        _ => None,
    };
    // `ObjectNotFoundException` becomes `ErrorToFolderNotFound`; an id that is not one is malformed.
    let Some(folder_id) = folder_id else { return Err(error(TYPE, "ErrorInvalidIdMalformed", "Id must be non-empty.")) };
    let Ok(folder) = r.state.store.folder(acct.id, folder_id).await else {
        return Err(error(TYPE, "ErrorToFolderNotFound", "The destination folder could not be found."));
    };
    // `StoreObjectType.CalendarFolder`.
    if !folder.folder_class.to_ascii_lowercase().starts_with("ipf.appointment") {
        return Err(error(TYPE, "ErrorCannotCreateCalendarItemInNonCalendarFolder", "Cannot create a calendar item in a non-calendar folder."));
    }
    Ok(folder)
}

/// `ImportCalendarEvent`: `request` body `{ImportedItemFolderId, Content, AttachmentId}`.
pub async fn import_calendar_event(r: &Req, acct: &Account, req: &Value) -> Answer {
    Box::pin(import_inner(r, acct, req)).await
}

async fn import_inner(r: &Req, acct: &Account, req: &Value) -> Answer {
    let b = body_of(req);
    let content = b["Content"].as_str();
    let attachment = b["AttachmentId"].as_str().filter(|s| !s.is_empty());
    if content.is_none_or(str::is_empty) && attachment.is_none() {
        return invalid("The request must contain the content of an iCal file or an attachment id.");
    }
    let data;
    let folder;
    if let Some(content) = content {
        // `ContentString`'s setter is `Convert.FromBase64String`: a bound before the decode keeps a huge string from being read.
        if content.len() > MAX_BYTES / 3 * 4 + 8 {
            return invalid("The iCal file is too large to import.");
        }
        let Ok(bytes) = B64.decode(content.trim()) else {
            return Answer::Fault("OwaSerializationException", "Cannot deserialize object of type ImportCalendarEventRequest");
        };
        data = bytes;
        if let Some(a) = size_check(data.len()) {
            return a;
        }
        // A null `ImportedItemFolderId` is `ErrorInvalidFolderId`.
        let Some(target) = b.get("ImportedItemFolderId").filter(|v| v.is_object()) else {
            return error(TYPE, "ErrorInvalidFolderId", "The folder ID is not valid.");
        };
        folder = match target_folder(r, acct, target).await {
            Ok(f) => f,
            Err(a) => return a,
        };
    } else {
        let id = attachment.unwrap_or_default();
        let Ok(file) = crate::attachments::fetch(r, acct, id).await else {
            return error(TYPE, "ErrorItemNotFound", "The specified object was not found in the store.");
        };
        if let Some(a) = size_check(file.data.len()) {
            return a;
        }
        data = file.data;
        // The attachment's events go to the default calendar.
        folder = match r.state.store.folder_by_role(acct.id, FolderRole::Calendar).await {
            Ok(f) => f,
            Err(_) => return error(TYPE, "ErrorInternalServerError", "An internal server error occurred. The operation failed."),
        };
    }
    let failed = || error(TYPE, "ErrorInvalidOperation", "The content could not be converted.");
    let text = String::from_utf8_lossy(&data);
    // `ConversionFailedException` / `ExchangeDataException` are errors of the result: no event imported is `Failed`.
    let Ok(cal) = ex_cal::ical::Calendar::parse(&text) else { return failed() };
    if cal.events.len() > MAX_EVENTS {
        return failed();
    }
    let zone = crate::calendar::request_zone(req);
    let imported = ex_cal::ical::items_from_calendar(&cal, &ex_cal::ical::ImportOptions::new(zone, Utc::now()));
    let store = &r.state.store;
    // `RetrieveSnapshots`: the items of the folder by their iCalendar uid.
    let mut existing: HashMap<String, (i64, CalendarItem)> = HashMap::new();
    for it in store.calendar_window(acct.id, folder.id, chrono::DateTime::<Utc>::MIN_UTC, chrono::DateTime::<Utc>::MAX_UTC).await.unwrap_or_default() {
        let c = CalendarItem::from_props(&it.props);
        if !c.uid.is_empty() {
            existing.insert(c.uid.clone(), (it.id, c));
        }
    }
    let (mut count, mut errors) = (0usize, 0usize);
    for im in imported {
        // A cancellation or a reply is no calendar item to import (`NotSupportedICalMethodToBeImported`); an occurrence whose
        // series is not in the data is not applied here.
        let method_ok = !matches!(im.method, Some(ex_cal::ical::Method::Cancel | ex_cal::ical::Method::Reply | ex_cal::ical::Method::Counter | ex_cal::ical::Method::DeclineCounter | ex_cal::ical::Method::Refresh | ex_cal::ical::Method::Add));
        if !method_ok || im.recurrence_id.is_some() {
            errors += 1;
            continue;
        }
        let mut item = im.item;
        if let Some(body) = item.body.as_mut()
            && body.text.chars().count() > MAX_BODY_CHARS
        {
            body.text = body.text.chars().take(MAX_BODY_CHARS).collect();
        }
        match existing.get(&item.uid) {
            // `CompareToCalendarItem`: the stored item is more recent: `ICalItemOutOfDateToBeImported`.
            Some((_, old)) if (item.sequence, item.dtstamp) < (old.sequence, old.dtstamp) => errors += 1,
            // The same or a newer version: updated; one that is the same is counted as found unchanged.
            Some((id, old)) => {
                if *old != item {
                    let subject = item.subject.clone();
                    if store.update_props(acct.id, *id, &subject, &item.to_props()).await.is_err() {
                        errors += 1;
                        continue;
                    }
                }
                count += 1;
            }
            None => {
                let new = NewItem { item_class: "IPM.Appointment".into(), subject: item.subject.clone(), props: item.to_props(), flags: Flags::SEEN, keywords: Vec::new() };
                match store.create_item(acct.id, folder.id, new).await {
                    Ok(created) => {
                        if !item.uid.is_empty() {
                            existing.insert(item.uid.clone(), (created.id, item));
                        }
                        count += 1;
                    }
                    Err(_) => errors += 1,
                }
            }
        }
    }
    // `ImportCalendarResults.Result`: errors and nothing imported is `Failed`.
    if count == 0 && errors > 0 {
        return failed();
    }
    respond(message(TYPE, "NoError", "Success", None, vec![("NumberOfEventsImported", json!(count))]))
}
