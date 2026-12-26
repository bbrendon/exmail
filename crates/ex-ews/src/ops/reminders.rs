//! `GetReminders` and `PerformReminderAction`: the reminder pane / pop-up of the clients.
//!
//! The search folder spans the calendar and the Birthdays calendar; an item with
//! `CalendarItemBaseSchema.BirthdayContactId` is a birthday reminder (`ReminderGroupTypes` Calendar|Birthdays, which
//! the SOAP `Reminder` does not carry). exmail keeps no dismissal state besides the item's `ReminderDismissed` /
//! `ReminderSnoozedTo` / `ReminderNextTime` members, so a reminder stays until its appointment is over
//! (`ReminderTypes.Current`: `EndTime >= window start`) or its task is complete. The window and the counts follow `Execute`:
//! the end is capped to a year after the later of now and the begin time, at most 200 reminders (a smaller `MaxItems`
//! wins), a quarter of the slots reserved for the upcoming ones (`TriageReminders`).
//!
//! `PerformReminderAction` (`Services.Core.PerformReminderAction`) dismisses or snoozes the reminders of appointments: of an
//! occurrence the series' reminder is changed (`Reminder.Dismiss(originalStart)` moves its next time past the occurrence,
//! `Snooze` sets it), a series itself is refused (an `ArgumentException`: the item keeps the request's id in the answer).

use super::{misc::single, require};
use crate::{
    Ctx,
    error::{EwsError, R},
    ids,
    xml::{self, NS_M, NS_T, Node, Out},
};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use ex_store::FolderRole;
use serde_json::{Value, json};
use std::collections::HashSet;

const MAX_RETURNED: usize = 200;
/// `CalendarItemBaseSchema.BirthdayContactId`: set on the Birthday Assistant's events.
const MARK_CONTACT: &str = "BirthdayContactId";
/// `ObjectClass.BirthdayCalendarFolder`.
const BIRTHDAY_FOLDER_CLASS: &str = "IPF.Appointment.Birthday";
/// `ExDateTime.MinValue` as the service writes it for a task's start and end.
const TASK_DATE_SENTINEL: &str = "0001-01-02T00:00:00Z";

fn time(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    let s = if s.ends_with('Z') || s.contains('+') || s.rfind('-').is_some_and(|i| i > 9) { s.to_owned() } else { format!("{s}Z") };
    DateTime::parse_from_rfc3339(&s).ok().map(|d| d.with_timezone(&Utc))
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn descendant<'a>(n: &'a Node, name: &str) -> Option<&'a Node> {
    if n.name == name {
        return Some(n);
    }
    n.children.iter().find_map(|c| descendant(c, name))
}

struct Row {
    due: DateTime<Utc>,
    xml: String,
}

/// FindItem over `parent` (an XML folder reference), the items of its answer.
async fn find(ctx: &Ctx, parent: &str, fields: &[&str], view: Option<(DateTime<Utc>, DateTime<Utc>)>) -> Vec<Node> {
    let mut x = format!(r#"<m:FindItem Traversal="Shallow" xmlns:m="{NS_M}" xmlns:t="{NS_T}"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>"#);
    for f in fields {
        x.push_str(&format!(r#"<t:FieldURI FieldURI="{f}"/>"#));
    }
    x.push_str("</t:AdditionalProperties></m:ItemShape>");
    if let Some((a, b)) = view {
        x.push_str(&format!(r#"<m:CalendarView StartDate="{}" EndDate="{}"/>"#, stamp(a), stamp(b)));
    }
    x.push_str(&format!("<m:ParentFolderIds>{parent}</m:ParentFolderIds></m:FindItem>"));
    let Ok(node) = xml::parse(x.as_bytes()) else { return Vec::new() };
    let answer = match super::query::find_item(ctx, &node).await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!(user = %ctx.acct.primary_address, code = e.code, "GetReminders: a folder could not be read, its reminders are left out");
            return Vec::new();
        }
    };
    let Ok(doc) = xml::parse(answer.as_bytes()) else { return Vec::new() };
    if descendant(&doc, "FindItemResponseMessage").and_then(|m| m.attr("ResponseClass")) != Some("Success") {
        tracing::warn!(user = %ctx.acct.primary_address, "GetReminders: a folder could not be read, its reminders are left out");
    }
    descendant(&doc, "Items").map(|i| i.children.clone()).unwrap_or_default()
}

/// The ids of the items of a folder that carry `BirthdayContactId`.
async fn birthday_marked(ctx: &Ctx, folder: i64) -> HashSet<i64> {
    ctx.store()
        .items(ctx.aid(), folder)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.props.get(MARK_CONTACT).is_some_and(|v| !v.is_null()))
        .map(|i| i.id)
        .collect()
}

fn item_id_attrs(n: &Node) -> (String, String) {
    let id = n.t("ItemId");
    (id.and_then(|i| i.attr("Id")).unwrap_or_default().to_owned(), id.and_then(|i| i.attr("ChangeKey")).unwrap_or_default().to_owned())
}

#[allow(clippy::too_many_arguments)]
fn reminder_xml(subject: &str, location: &str, due: &str, start: &str, end: &str, item: (&str, &str), master: Option<(&str, &str)>, group: &str, uid: &str) -> String {
    let mut o = Out::new();
    o.start("t:Reminder", &[]);
    o.el("t:Subject", subject);
    o.el("t:Location", location);
    o.el("t:ReminderTime", due);
    o.el("t:StartDate", start);
    o.el("t:EndDate", end);
    o.empty("t:ItemId", &[("Id", item.0), ("ChangeKey", item.1)]);
    if let Some((id, key)) = master {
        o.empty("t:RecurringMasterItemId", &[("Id", id), ("ChangeKey", key)]);
    }
    o.el("t:ReminderGroup", group);
    o.el("t:UID", uid);
    o.end("t:Reminder");
    o.finish()
}

pub async fn get_reminders(ctx: &Ctx, req: &Node) -> R<String> {
    let now = Utc::now();
    let min = DateTime::<Utc>::MIN_UTC;
    let begin = req.m("BeginTime").and_then(|n| time(n.trimmed())).filter(|b| *b > min + Duration::days(366)).unwrap_or(min);
    let mut end = req.m("EndTime").and_then(|n| time(n.trimmed())).filter(|e| *e > min + Duration::days(1)).unwrap_or(DateTime::<Utc>::MAX_UTC);
    let kind = req.m("ReminderType").map(|n| n.trimmed()).unwrap_or("All");
    // `GetRemindersInternal.Execute`: the window ends at most 365 days after the later of now and its begin.
    end = end.min(begin.max(now) + Duration::days(365));
    let max = req.m("MaxItems").and_then(|n| n.trimmed().parse::<i64>().ok()).filter(|m| *m > 0 && (*m as usize) < MAX_RETURNED).map_or(MAX_RETURNED, |m| m as usize);
    let from = begin.max(now);

    let folders = ctx.store().folders(ctx.aid()).await?;
    let birthday_folder = folders.iter().find(|f| f.folder_class.eq_ignore_ascii_case(BIRTHDAY_FOLDER_CLASS) && !f.deleted).map(|f| f.id);
    let mut marked: HashSet<i64> = HashSet::new();
    if let Ok(calendar) = ctx.store().folder_by_role(ctx.aid(), FolderRole::Calendar).await {
        marked.extend(birthday_marked(ctx, calendar.id).await);
    }
    if let Some(f) = birthday_folder {
        marked.extend(birthday_marked(ctx, f).await);
    }
    let mut parents = vec![r#"<t:DistinguishedFolderId Id="calendar"/>"#.to_owned()];
    if let Some(f) = birthday_folder {
        parents.push(format!(r#"<t:FolderId Id="{}"/>"#, ids::encode_folder(&ctx.ids, f)));
    }
    let ids_ctx = crate::EwsIds::new(&ctx.acct);
    let mut rows: Vec<Row> = Vec::new();
    for parent in parents {
        let fields = ["item:Subject", "calendar:Location", "calendar:UID", "calendar:Start", "calendar:End", "item:ReminderIsSet", "item:ReminderMinutesBeforeStart"];
        for it in find(ctx, &parent, &fields, Some((from, end + Duration::days(14)))).await {
            if it.t_text("ReminderIsSet").and_then(xml::parse_bool) != Some(true) {
                continue;
            }
            let (Some(start), Some(stop)) = (it.t_text("Start").and_then(time), it.t_text("End").and_then(time)) else { continue };
            let (id, key) = item_id_attrs(&it);
            let Some((store_id, _)) = ids_ctx.item_and_occurrence(&id) else { continue };
            let Ok(stored) = ctx.store().item(ctx.aid(), store_id).await else { continue };
            let minutes = it.t_text("ReminderMinutesBeforeStart").and_then(|m| m.parse().ok()).unwrap_or(0);
            let due = crate::props::signal_time(&stored.props, start, minutes);
            if due > end || stop < from {
                continue;
            }
            let _birthday = marked.contains(&store_id);
            let master = crate::occurrence_master_id(&id, &ctx.acct.primary_address);
            let (s, e) = (ctx.tz.xsd(start), ctx.tz.xsd(stop));
            let xml = reminder_xml(
                it.t_text("Subject").unwrap_or(""),
                it.t_text("Location").unwrap_or(""),
                &ctx.tz.xsd(due),
                &s,
                &e,
                (&id, &key),
                master.as_deref().map(|m| (m, key.as_str())),
                "Calendar",
                it.t_text("UID").unwrap_or(""),
            );
            rows.push(Row { due, xml });
        }
    }
    for it in find(ctx, r#"<t:DistinguishedFolderId Id="tasks"/>"#, &["item:Subject", "item:ReminderIsSet", "item:ReminderDueBy", "task:IsComplete"], None).await {
        if it.t_text("ReminderIsSet").and_then(xml::parse_bool) != Some(true) || it.t_text("IsComplete").and_then(xml::parse_bool) == Some(true) {
            continue;
        }
        let Some(due) = it.t_text("ReminderDueBy").and_then(time) else { continue };
        if due > end || (kind == "Old" && due >= end) {
            continue;
        }
        let (id, key) = item_id_attrs(&it);
        let xml = reminder_xml(it.t_text("Subject").unwrap_or(""), "", &ctx.tz.xsd(due), TASK_DATE_SENTINEL, TASK_DATE_SENTINEL, (&id, &key), None, "Task", &id);
        rows.push(Row { due, xml });
    }
    rows.sort_by_key(|r| r.due);
    // `TriageReminders`: when there are too many, the upcoming ones get a quarter of the slots, the rest are the latest active ones.
    let (active, upcoming): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.due <= now);
    let chosen: Vec<Row> = if active.len() + upcoming.len() <= max {
        active.into_iter().chain(upcoming).collect()
    } else {
        let up_slots = max / 4;
        let act_slots = max - up_slots;
        let take_active = if active.len() > act_slots && upcoming.len() > up_slots {
            act_slots
        } else if active.len() <= act_slots {
            active.len()
        } else {
            max - upcoming.len()
        };
        let skip = active.len() - take_active;
        active.into_iter().skip(skip).chain(upcoming.into_iter().take(max - take_active)).collect()
    };
    let mut o = Out::new();
    o.start("m:Reminders", &[]);
    for r in &chosen {
        o.raw(&r.xml);
    }
    o.end("m:Reminders");
    Ok(single("GetReminders", Ok(o.finish())))
}

/// `ExDateTimeConverter.ParseTimeZoneRelated`: a time with an offset (or `Z`) is exact, one without is a wall-clock time of
/// `zone` (the item's `StartTimeZone`; the server's time zone without one).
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

pub async fn perform_reminder_action(ctx: &Ctx, req: &Node) -> R<String> {
    let actions: Vec<&Node> = require(req.m("ReminderItemActions"), "ReminderItemActions")?.all(NS_T, "ReminderItemAction").collect();
    if actions.is_empty() {
        return Err(EwsError::new("ErrorInternalServerError"));
    }
    let mut done: Vec<(String, String)> = Vec::new();
    for a in actions {
        let Some(item) = a.t("ItemId") else { continue };
        let (Some(id), Some(key)) = (item.attr("Id").filter(|s| !s.is_empty()), item.attr("ChangeKey").filter(|s| !s.is_empty())) else { continue };
        let snooze = a.t_text("ActionType").map(str::trim) == Some("Snooze");
        let answered = change_reminder(ctx, id, snooze, a.t_text("NewReminderTime")).await.unwrap_or_else(|| (id.to_owned(), key.to_owned()));
        done.push(answered);
    }
    let mut o = Out::new();
    o.start("m:UpdatedItemIds", &[]);
    for (id, key) in &done {
        o.empty("t:ItemId", &[("Id", id), ("ChangeKey", key)]);
    }
    o.end("m:UpdatedItemIds");
    Ok(single("PerformReminderAction", Ok(o.finish())))
}

/// Changes the reminder; the id and change key of the item that was saved, `None` when nothing could be changed.
async fn change_reminder(ctx: &Ctx, id: &str, snooze: bool, new_time: Option<&str>) -> Option<(String, String)> {
    let ids_ctx = crate::EwsIds::new(&ctx.acct);
    let (item_id, occurrence) = ids_ctx.item_and_occurrence(id)?;
    let item = ctx.store().item(ctx.aid(), item_id).await.ok()?;
    if !item.item_class.starts_with("IPM.Appointment") {
        return None;
    }
    let mut props = item.props.clone();
    let recurring = props.get("recurrence").is_some_and(Value::is_object);
    // A series is refused (`ArgumentException`); an occurrence changes its series.
    if recurring && occurrence.is_none() {
        return None;
    }
    // `ParseTimeZoneRelated(NewReminderTime, CalendarItemBase.StartTimeZone)` - the item's own zone, the server's without one.
    let zone = ["timezone", "StartTimeZone"].iter().find_map(|k| props.get(*k).and_then(Value::as_str).filter(|z| !z.is_empty())).and_then(ex_cal::Zone::resolve);
    let new_time = new_time.and_then(|s| parse_time_in(zone.as_ref(), s));
    let map = props.as_object_mut()?;
    let minutes = map.get("reminder_minutes").and_then(Value::as_i64);
    if let Some(start) = occurrence {
        // The next time of the series' reminder: a snooze sets it, `Reminder.Dismiss(originalStart)` moves it past this
        // occurrence's reminder (here: one second after it, the next occurrence being later).
        let next = if snooze { new_time? } else { DateTime::from_timestamp(start, 0)? - Duration::minutes(minutes?) + Duration::seconds(1) };
        map.insert("ReminderNextTime".into(), json!(stamp(next)));
    } else if snooze {
        // `Reminder.Snooze(now, newTime)`: a snooze without a valid time fails and leaves the item alone.
        map.remove("ReminderDismissed");
        map.insert("ReminderSnoozedTo".into(), json!(stamp(new_time?)));
    } else {
        map.remove("ReminderSnoozedTo");
        map.insert("ReminderDismissed".into(), json!(true));
    }
    let saved = ctx.store().update_props(ctx.aid(), item_id, &item.subject, &props).await.ok()?;
    Some((ids::item_id(&ctx.ids, &saved), ids::change_key(&ctx.ids.guid, ids::Kind::Item, saved.modseq)))
}
