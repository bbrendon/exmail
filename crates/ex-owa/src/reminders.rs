//! `GetReminders` (`Microsoft.Exchange.Services.Core.GetRemindersInternal`): the reminders of the calendar, the Birthdays
//! calendar and the tasks that are due, the data of the reminder pane and the pop-up of the client.
//!
//! Exchange reads them from the Reminders search folder ordered by `ReminderNextTime`; exmail has no such folder, so the reminder
//! time is computed from the items: an appointment's start minus its `ReminderMinutesBeforeStart` (each occurrence of a series on
//! its own), a task's reminder time. The search folder spans the calendar and the Birthdays calendar; a calendar row whose item has
//! `CalendarItemBaseSchema.BirthdayContactId` is a birthday reminder and carries `ReminderGroupTypes` Calendar|Birthdays (5)
//! (`ReminderMatchesRequest`). Exchange clears `ReminderIsSet` / moves `ReminderNextTime` when the user dismisses a reminder;
//! exmail keeps no dismissal state yet, so a reminder stays until its appointment is over (`ReminderTypes.Current`'s condition:
//! `EndTime >= window start`) or its task is complete. The window and the counts follow `Execute`: the end is capped to a year
//! after the later of now and the begin time, at most 200 reminders (`MaxItems` less than that), a quarter of the slots
//! reserved for the upcoming ones.

use crate::service;
use chrono::{DateTime, Duration, Utc};
use ex_http::AppState;
use ex_store::{Account, FolderRole};
use serde_json::{Value, json};
use std::collections::HashSet;

const MAX_RETURNED: usize = 200;
/// `ReminderGroupTypes` (`Microsoft.Exchange.Services.Core.Types`): Calendar 1, Task 2, Birthdays 4.
const CALENDAR: i64 = 1;
const TASK: i64 = 2;
const BIRTHDAYS: i64 = 4;
/// `CalendarItemBaseSchema.BirthdayContactId`: set on the Birthday Assistant's events.
const MARK_CONTACT: &str = "BirthdayContactId";
/// `ObjectClass.BirthdayCalendarFolder` (`IPF.Appointment.Birthday`).
const BIRTHDAY_FOLDER_CLASS: &str = "IPF.Appointment.Birthday";
/// `ExDateTime.MinValue` as `ExDateTimeConverter.ToSoapHeaderTimeZoneRelatedXsdDateTime` writes it (lab).
const TASK_DATE_SENTINEL: &str = "0001-01-02T00:00:00Z";

fn time(v: &Value) -> Option<DateTime<Utc>> {
    let s = v.as_str()?;
    let s = if s.ends_with('Z') || s.contains('+') { s.to_owned() } else { format!("{s}Z") };
    DateTime::parse_from_rfc3339(&s).ok().map(|d| d.with_timezone(&Utc))
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The `ParentFolderIds` of the calendar (`DistinguishedFolderId calendar`) and of the Birthdays calendar (its folder id).
fn calendar_parent() -> Value {
    json!({"__type": "DistinguishedFolderId:#Exchange", "Id": "calendar"})
}

fn folder_parent(id: &ex_ews::EwsIds, folder: i64) -> Value {
    json!({"__type": "FolderId:#Exchange", "Id": id.folder(folder)})
}

async fn items(state: &AppState, acct: &Account, parent: Value, view: Option<(DateTime<Utc>, DateTime<Utc>)>) -> Vec<Value> {
    let props = ["Subject", "Location", "UID", "Start", "End", "ReminderIsSet", "ReminderDueBy", "ReminderMinutesBeforeStart", "TaskIsComplete", "TaskStartDate", "TaskDueDate"];
    let mut body = json!({
        "ItemShape": {"BaseShape": "IdOnly", "AdditionalProperties": props.iter().map(|p| json!({"__type": "PropertyUri:#Exchange", "FieldURI": p})).collect::<Vec<_>>()},
        "Traversal": "Shallow", "ParentFolderIds": [parent]});
    if let Some((a, b)) = view {
        body["CalendarView"] = json!({"StartDate": stamp(a), "EndDate": stamp(b)});
    }
    let req = json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body});
    match service::run_ews(state, acct, "FindItem", &req).await {
        Ok(v) => {
            let m = v.pointer("/Body/ResponseMessages/Items/0");
            if m.and_then(|m| m.get("ResponseClass")).and_then(Value::as_str) != Some("Success") {
                let code = m.and_then(|m| m.get("ResponseCode")).and_then(Value::as_str).unwrap_or("").to_owned();
                tracing::warn!(user = %acct.primary_address, %code, "GetReminders: a folder could not be read, its reminders are left out");
            }
            v.pointer("/Body/ResponseMessages/Items/0/RootFolder/Items").and_then(Value::as_array).cloned().unwrap_or_default()
        }
        Err((code, message)) => {
            tracing::warn!(user = %acct.primary_address, %code, %message, "GetReminders: a folder could not be read, its reminders are left out");
            Vec::new()
        }
    }
}

/// The item ids of a folder whose items carry `CalendarItemBaseSchema.BirthdayContactId` (`ReminderMatchesRequest`'s
/// `reminderGroupTypes |= ReminderGroupTypes.Birthdays`).
async fn birthday_marked(state: &AppState, acct: &Account, folder: i64) -> HashSet<i64> {
    state
        .store
        .items(acct.id, folder)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.props.get(MARK_CONTACT).is_some_and(|v| !v.is_null()))
        .map(|i| i.id)
        .collect()
}

/// `GetReminders`: `Body` of the request is `BeginTime`, `EndTime`, `MaxItems`, `ReminderType`.
pub async fn get_reminders(state: &AppState, acct: &Account, body: &Value) -> Value {
    let now = Utc::now();
    let begin = time(&body["BeginTime"]);
    let min = DateTime::<Utc>::MIN_UTC;
    let begin = begin.filter(|b| *b > min + Duration::days(366)).unwrap_or(min);
    let mut end = time(&body["EndTime"]).filter(|e| *e > min + Duration::days(1)).unwrap_or(DateTime::<Utc>::MAX_UTC);
    let kind = body["ReminderType"].as_str().unwrap_or("All");
    // `Execute`: the window ends at most 365 days after the later of now and its begin.
    let cap = begin.max(now) + Duration::days(365);
    end = end.min(cap);
    let max = body["MaxItems"].as_i64().filter(|m| *m > 0 && (*m as usize) < MAX_RETURNED).map_or(MAX_RETURNED, |m| m as usize);

    // (reminder time, group, row)
    let mut rows: Vec<(DateTime<Utc>, Value)> = Vec::new();
    let from = if begin > now { begin } else { now };
    // The Reminders search folder spans the calendar and the Birthdays default folder. exmail has no search folder: it
    // reads both folders and ORs the Birthdays group in when the item carries `BirthdayContactId`.
    let ids = ex_ews::EwsIds::new(acct);
    let folders = state.store.folders(acct.id).await.unwrap_or_default();
    let birthday_folder = folders.iter().find(|f| f.folder_class.eq_ignore_ascii_case(BIRTHDAY_FOLDER_CLASS) && !f.deleted).map(|f| f.id);
    let mut marked: HashSet<i64> = HashSet::new();
    if let Ok(calendar) = state.store.folder_by_role(acct.id, FolderRole::Calendar).await {
        marked.extend(birthday_marked(state, acct, calendar.id).await);
    }
    if let Some(f) = birthday_folder {
        marked.extend(birthday_marked(state, acct, f).await);
    }
    let mut parents = vec![calendar_parent()];
    if let Some(f) = birthday_folder {
        parents.push(folder_parent(&ids, f));
    }
    for parent in parents {
        for it in items(state, acct, parent, Some((from, end + Duration::days(14)))).await {
            if it["ReminderIsSet"] != true {
                continue;
            }
            let (Some(start), Some(stop)) = (time(&it["Start"]), time(&it["End"])) else { continue };
            let Some((store_id, _)) = it["ItemId"]["Id"].as_str().and_then(|s| ids.item_and_occurrence(s)) else { continue };
            let Ok(stored) = state.store.item(acct.id, store_id).await else { continue };
            let due = ex_ews::reminder_signal_time(&stored.props, start, it["ReminderMinutesBeforeStart"].as_str().and_then(|m| m.parse().ok()).or_else(|| it["ReminderMinutesBeforeStart"].as_i64()).unwrap_or(0));
            if due > end || stop < from {
                continue;
            }
            let mut group = CALENDAR;
            if let Some((id, _)) = it["ItemId"]["Id"].as_str().and_then(|s| ids.item_and_occurrence(s))
                && marked.contains(&id)
            {
                group |= BIRTHDAYS;
            }
            rows.push((due, json!({"ReminderGroupTypes": group, "Subject": it["Subject"].as_str().unwrap_or(""), "Location": it["Location"].as_str().unwrap_or(""),
                "ReminderTime": stamp(due), "StartDate": stamp(start), "EndDate": stamp(stop), "ItemId": it["ItemId"], "UID": it["UID"].as_str().unwrap_or(""),
                "JoinOnlineMeetingUrl": ""})));
            // Lab: the reminder of an occurrence names its series (`RecurringMasterItemId`).
            if let Some(master) = it["ItemId"]["Id"].as_str().and_then(|id| ex_ews::occurrence_master_id(id, &acct.primary_address))
                && let Some(row) = rows.last_mut().and_then(|r| r.1.as_object_mut())
            {
                row.insert("RecurringMasterItemId".into(), json!({"Id": master, "ChangeKey": it["ItemId"]["ChangeKey"]}));
            }
        }
    }
    for it in items(state, acct, json!({"__type": "DistinguishedFolderId:#Exchange", "Id": "tasks"}), None).await {
        if it["ReminderIsSet"] != true || it["IsComplete"] == true || it["TaskIsComplete"] == true {
            continue;
        }
        let Some(due) = time(&it["ReminderDueBy"]) else { continue };
        if due > end || (kind == "Old" && due >= end) {
            continue;
        }
        // `ReminderGroup` is the enum's
        // value (Calendar 0, Task 1) and `UID` falls back to the item id when the item has no iCalendar UID
        // (`ReminderType.UID` getter).
        let uid = it["UID"].as_str().filter(|u| !u.is_empty()).or_else(|| it["ItemId"]["Id"].as_str()).unwrap_or("");
        rows.push((due, json!({"ReminderGroupTypes": TASK, "ReminderGroup": 1, "Subject": it["Subject"].as_str().unwrap_or(""), "Location": "",
            "ReminderTime": stamp(due), "StartDate": TASK_DATE_SENTINEL, "EndDate": TASK_DATE_SENTINEL,
            "ItemId": it["ItemId"], "UID": uid, "JoinOnlineMeetingUrl": ""})));
    }
    rows.sort_by_key(|r| r.0);
    // `TriageReminders`: when there are too many, the upcoming ones get a quarter of the slots, the rest are the latest active ones.
    let (active, upcoming): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.0 <= now);
    let reminders: Vec<Value> = if active.len() + upcoming.len() <= max {
        active.into_iter().chain(upcoming).map(|r| r.1).collect()
    } else {
        let up_slots = max / 4;
        let act_slots = max - up_slots;
        let take_active = if active.len() > act_slots && upcoming.len() > up_slots { act_slots } else if active.len() <= act_slots { active.len() } else { max - upcoming.len() };
        let skip = active.len() - take_active;
        active.into_iter().skip(skip).map(|r| r.1).chain(upcoming.into_iter().take(max - take_active).map(|r| r.1)).collect()
    };
    json!({"Header": {"ServerVersionInfo": {"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_07_11"}},
        "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "Reminders": reminders}})
}
