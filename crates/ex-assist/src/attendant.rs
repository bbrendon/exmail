//! The Calendar Attendant at delivery.
//!
//! The store driver's `MeetingMessageProcessing.ProcessMessage` runs on every message delivered to a
//! mailbox whose `AutomateProcessing` is not `None` (and, for resources with `AutoAccept`, leaves the message to
//! the Resource Booking Attendant, see [`crate::booking`]): a request creates or updates the calendar item
//! (tentative with `AddNewRequestsTentatively`), a cancellation marks it cancelled, a response updates the
//! organizer's attendee tracking, an out-of-date message changes nothing. `OldMessageDeletion` then removes the
//! messages a newer one supersedes (`RemoveOldMeetingMessages`).

use crate::{
    Host, MailboxInfo, Result, booking,
    calendar::{self, Entry},
    meeting::{self, MeetingInfo},
    settings,
};
use chrono::{DateTime, Utc};
use ex_cal::{
    Zone,
    booking::{CalendarConfiguration, CalendarProcessing},
    ical::{Calendar, ImportOptions, Imported, Method, items_from_calendar},
    imip::{self, Extracted},
    itip::{self, Action, IgnoreReason, Outcome, ProcessContext},
};
use ex_pim::CalendarItem;
use ex_store::{Folder, FolderRole, Item};

/// A message that was just delivered to the Inbox of a mailbox.
pub struct Delivery<'a> {
    /// The stored Inbox item (a plain `IPM.Note` at this point).
    pub item: Item,
    pub raw: &'a [u8],
    /// The sender was authenticated as a mailbox of this organization.
    pub internal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Not a meeting message: delivered as it is.
    NotMeeting,
    /// A meeting message: class and properties set; nothing applied to the calendar.
    Stamped,
    /// A meeting message applied to the calendar.
    Processed,
    /// The message was removed from the Inbox (Deleted Items), handled by the booking attendant or superseded.
    Removed,
}

/// Header of a copy of a request forwarded to a resource delegate for approval; the value is the resource.
pub const DELEGATION_HEADER: &str = "X-MS-Exchange-Calendar-Delegation";

pub(crate) fn header(raw: &[u8], name: &str) -> Option<String> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").or_else(|| raw.windows(2).position(|w| w == b"\n\n")).unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..end]);
    let mut lines = head.lines().peekable();
    while let Some(l) = lines.next() {
        if let Some((n, v)) = l.split_once(':')
            && n.eq_ignore_ascii_case(name)
        {
            let mut v = v.trim().to_owned();
            while lines.peek().is_some_and(|n| n.starts_with([' ', '\t'])) {
                v.push(' ');
                v.push_str(lines.next().unwrap().trim());
            }
            return Some(v);
        }
    }
    None
}

/// First calendar object of the message that carries an iTIP method.
pub(crate) fn itip_calendar(ex: &Extracted) -> Option<Calendar> {
    ex.calendars().into_iter().find(|c| matches!(c.method, Some(Method::Request | Method::Cancel | Method::Reply | Method::Counter | Method::DeclineCounter | Method::Refresh)))
}

pub(crate) fn import_first(cal: &Calendar, now: DateTime<Utc>, zone: &Zone) -> Option<Imported> {
    items_from_calendar(cal, &ImportOptions::new(zone.clone(), now)).into_iter().next()
}

/// Moves a message to Deleted Items.
pub(crate) async fn remove_message(host: &dyn Host, account: i64, item: &Item) -> Result<()> {
    calendar::to_deleted(host.store(), account, item).await?;
    Ok(())
}

/// Properties of the message: from the processing outcome, else from the message alone.
pub(crate) fn message_info(outcome: Option<&Outcome>, cal: &Calendar, imp: Option<&Imported>, now: DateTime<Utc>, zone: &Zone, d: &Delivery<'_>) -> Option<(String, MeetingInfo)> {
    let props = outcome.and_then(|o| o.message.clone()).or_else(|| meeting::props_from_calendar(cal, now, zone))?;
    let mut info = MeetingInfo::from_props(&props);
    info.organizer = imp.and_then(|i| i.item.organizer.as_ref().map(|o| o.email.clone())).unwrap_or_default();
    info.external = !d.internal;
    info.response_requested = imp.is_none_or(|i| i.item.response_requested != Some(false));
    if let Some(i) = imp {
        let names = |kind: ex_pim::AttendeeKind| i.item.attendees.iter().filter(|a| a.kind == kind).map(|a| if a.name.is_empty() { a.email.as_str() } else { a.name.as_str() }).collect::<Vec<_>>().join("; ");
        (info.to_attendees, info.cc_attendees) = (names(ex_pim::AttendeeKind::Required), names(ex_pim::AttendeeKind::Optional));
        info.intended_busy = i.item.extra.get("intended_busy").and_then(|v| v.as_str()).map(str::to_owned);
    }
    (info.has_body, info.has_attachments) = meeting::body_and_attachments(d.raw);
    Some((props.message_class.to_owned(), info))
}

/// Applies one outcome to the calendar; returns the calendar item it touched.
///
/// `request_index` is the conversation index of the delivered request a new calendar item is made from.
pub(crate) async fn apply(host: &dyn Host, account: i64, folder: &Folder, entries: &[Entry], o: &Outcome, me: &MailboxInfo, request_index: Option<&[u8]>) -> Result<Option<Item>> {
    let store = host.store();
    Ok(match &o.action {
        Action::Create(c) => Some(calendar::create_indexed(store, account, folder.id, c, request_index.map(<[u8]>::to_vec)).await?),
        Action::Replace { index, item } => Some(calendar::save(store, account, &entries[*index].item, item).await?),
        Action::Delete { index } => {
            calendar::to_deleted(store, account, &entries[*index].item).await?;
            None
        }
        Action::Resend { index, to } => {
            // A REFRESH makes the organizer send the current version to that attendee only.
            let c = &entries[*index].cal;
            if let Ok(mut msg) = itip::request(c, true, &ex_cal::ical::ExportOptions::new(Utc::now())) {
                msg.to = vec![to.clone()];
                if let Ok(raw) = meeting::compose(&msg, &me.display_name, Utc::now(), host.hostname(), None, None) {
                    let raw = meeting::with_thread_index(raw, entries[*index].item.conv_index.as_deref());
                    let _ = host.send(account, raw, vec![to.clone()]).await;
                }
            }
            None
        }
        Action::Ignore(_) => None,
    })
}

/// A repair update leaves the attendee's answer, status and attachments as they are.
fn keep_answer(o: &mut Outcome, entries: &[Entry], me: &MailboxInfo) {
    let Action::Replace { index, item } = &mut o.action else { return };
    let old = &entries[*index].cal;
    item.my_response = old.my_response;
    item.busy = old.busy;
    item.attachments = old.attachments.clone();
    for x in &mut item.exceptions {
        x.attachments = old.exceptions.iter().find(|o| o.original_start == x.original_start).map(|o| o.attachments.clone()).unwrap_or_default();
    }
    if let Some(r) = old.my_response
        && let Some(a) = item.attendees.iter_mut().find(|a| me.owns(&a.email))
    {
        a.response = r;
    }
    o.critical = false;
    if let Some(m) = o.message.as_mut() {
        m.meeting_type = itip::meeting_type::INFO;
    }
}

/// What was done, for the log: never the item itself (it holds the meeting's text and files).
fn action_name(a: &Action) -> String {
    match a {
        Action::Create(_) => "create".into(),
        Action::Replace { .. } => "replace".into(),
        Action::Delete { .. } => "delete".into(),
        Action::Resend { .. } => "resend".into(),
        Action::Ignore(r) => format!("ignore: {r:?}"),
    }
}

fn out_of_date(o: &Outcome) -> bool {
    matches!(o.action, Action::Ignore(IgnoreReason::Stale | IgnoreReason::Duplicate | IgnoreReason::Outdated))
}

/// Processes a message delivered to the Inbox of `account`.
pub async fn process(host: &dyn Host, account: i64, d: Delivery<'_>) -> Result<Verdict> {
    let Some(me) = host.mailbox(account) else { return Ok(Verdict::NotMeeting) };
    let cfg = settings::load(host, account);
    let resource_booking = me.is_resource() && cfg.automate_processing == CalendarProcessing::AutoAccept;
    let extracted = imip::extract(d.raw).ok();
    let cal = extracted.as_ref().and_then(itip_calendar);
    let Some(cal) = cal else {
        // The Resource Booking Attendant deletes everything that is not a meeting message
        // (`DeleteNonCalendarItems`).
        if resource_booking && cfg.delete_non_calendar_items {
            remove_message(host, account, &d.item).await?;
            return Ok(Verdict::Removed);
        }
        return Ok(Verdict::NotMeeting);
    };
    let extracted = extracted.unwrap();
    let sender = extracted.from.clone();
    let now = Utc::now();
    let zone = Zone::utc();
    let imp = import_first(&cal, now, &zone);
    // A request forwarded to a resource delegate for approval represents the resource: it is applied to
    // nothing here.
    if let Some(resource) = header(d.raw, DELEGATION_HEADER) {
        if let Some((class, mut info)) = message_info(None, &cal, imp.as_ref(), now, &zone, &d) {
            info.represents = Some(resource);
            meeting::stamp(host.store(), account, &d.item, &class, &info).await?;
        }
        return Ok(Verdict::Stamped);
    }
    if resource_booking {
        return booking::process(host, &me, &cfg, &d, &cal, imp.as_ref(), sender.as_deref()).await;
    }
    // AutomateProcessing None, or SkipProcessing: the message is classified and left alone.
    if cfg.automate_processing == CalendarProcessing::None || cfg.skip_processing {
        if let Some((class, info)) = message_info(None, &cal, imp.as_ref(), now, &zone, &d) {
            meeting::stamp(host.store(), account, &d.item, &class, &info).await?;
        }
        return Ok(Verdict::Stamped);
    }
    let (folder, entries) = calendar::entries(host.store(), account).await?;
    let existing: Vec<CalendarItem> = entries.iter().map(|e| e.cal.clone()).collect();
    let mut ctx = ProcessContext::new(&me.addresses().iter().map(String::as_str).collect::<Vec<_>>(), now, zone.clone());
    ctx.sender = sender.clone();
    ctx.tentative_on_request = cfg.add_new_requests_tentatively;
    ctx.attachments = meeting::files_of(d.raw);
    let mut outcomes = itip::process(&cal, &existing, &ctx);
    // A Repair Update Message is an `InformationalUpdate` (`RumDecorator.AdjustRumMessage` sets
    // `AppointmentAuxiliaryFlags.RepairUpdateMessage`): it updates the item and keeps the attendee's answer.
    let repair_update = crate::repair::take_rum_mark(d.raw);
    if repair_update {
        for o in &mut outcomes {
            keep_answer(o, &entries, &me);
        }
    }
    tracing::debug!(account, method = ?cal.method, sender = ?sender, items = existing.len(), outcome = outcomes.first().map(|o| action_name(&o.action)), "calendar attendant");
    let mut touched: Option<Item> = None;
    for o in &outcomes {
        if let Some(i) = apply(host, account, &folder, &entries, o, &me, d.item.conv_index.as_deref()).await? {
            touched = Some(i);
        }
    }
    let first = outcomes.first();
    let processed = first.is_some_and(|o| !matches!(o.action, Action::Ignore(IgnoreReason::NoMatchingItem | IgnoreReason::Unauthorized | IgnoreReason::UnsupportedMethod(_) | IgnoreReason::Empty)));
    let own_request = first.is_some_and(|o| matches!(o.action, Action::Ignore(IgnoreReason::OwnMessage))) && cal.method == Some(Method::Request);
    let mut stamped = d.item.clone();
    if let Some((class, mut info)) = message_info(first, &cal, imp.as_ref(), now, &zone, &d) {
        info.calendar_processed = processed;
        info.out_of_date = first.is_some_and(out_of_date);
        if info.out_of_date && meeting::is_request_family(&class) {
            info.meeting_type = itip::meeting_type::OUT_OF_DATE;
        }
        info.repair_update = repair_update;
        info.calendar_item = touched.as_ref().map(|i| i.id);
        // Lab: a response carries the Location of the meeting it answers (the organizer's calendar item), not the
        // empty one of its REPLY calendar object.
        if meeting::is_response_family(&class)
            && info.location.is_empty()
            && let Some(Action::Replace { index, .. }) = first.map(|o| &o.action)
        {
            info.location = entries[*index].cal.location.clone();
        }
        stamped = meeting::stamp(host.store(), account, &d.item, &class, &info).await?;
    }
    // A request sent to its own organizer is delivered to Deleted Items (`ShouldDeliverToDeletedItems`).
    if own_request && sender.as_deref().is_some_and(|s| me.owns(s)) {
        remove_message(host, account, &stamped).await?;
        return Ok(Verdict::Removed);
    }
    if cfg.remove_old_meeting_messages && processed && old_message_deletion(host, account, &stamped).await? {
        return Ok(Verdict::Removed);
    }
    Ok(if processed { Verdict::Processed } else { Verdict::Stamped })
}

/// Removes the messages of the same meeting that a newer one supersedes. Returns true when `item` itself was
/// removed (an older message arriving after a newer one).
// Among the messages with the same GlobalObjectId in
// the mailbox (not Deleted Items or Junk E-mail) of the same family (request and cancellation together,
// responses of one sender together) only the latest by sequence number and sent time stays.
pub async fn old_message_deletion(host: &dyn Host, account: i64, item: &Item) -> Result<bool> {
    let store = host.store();
    let Some(info) = meeting::info_of(item) else { return Ok(false) };
    if info.clean_global_object_id.is_empty() {
        return Ok(false);
    }
    let deleted = store.folder_by_role(account, FolderRole::DeletedItems).await?.id;
    let junk = store.folder_by_role(account, FolderRole::JunkEmail).await.map(|f| f.id).ok();
    let inbox = store.folder_by_role(account, FolderRole::Inbox).await?;
    let request_family = meeting::is_request_family(&item.item_class);
    let response_family = meeting::is_response_family(&item.item_class);
    if !request_family && !response_family {
        return Ok(false);
    }
    if response_family {
        return response_deletion(host, account, item, &info, inbox.id, deleted, junk).await;
    }
    let key = |i: &Item, m: &MeetingInfo| (m.global_object_id.clone(), if response_family { i.from_addr.to_ascii_lowercase() } else { String::new() });
    let mine = key(item, &info);
    let mut group: Vec<(Item, MeetingInfo)> = meeting::messages_in(store, account, inbox.id)
        .await?
        .into_iter()
        .filter(|(i, m)| i.folder_id != deleted && Some(i.folder_id) != junk && key(i, m) == mine && if response_family { meeting::is_response_family(&i.item_class) } else { meeting::is_request_family(&i.item_class) })
        .collect();
    if group.len() < 2 {
        return Ok(false);
    }
    let rank = |i: &Item, m: &MeetingInfo| (m.appointment_sequence, m.appointment_sequence_time, i.id);
    group.sort_by_key(|g| rank(&g.0, &g.1));
    let latest = group.pop().unwrap().0.id;
    let mut removed_self = false;
    for (i, _) in group {
        if i.id == item.id {
            removed_self = true;
        }
        let _ = latest;
        calendar::to_deleted(store, account, &i).await?;
    }
    Ok(removed_self)
}

/// `OldMessageDeletion` for a meeting response: of the responses of one sender to one meeting, those of an older
/// sequence number go; with the same number an older response goes only when it has no body and no attachment
/// (a response that carries a comment is kept), and the new one replaces the previous latest only when it has
/// neither either. Returns true when `item` itself was removed.
async fn response_deletion(host: &dyn Host, account: i64, item: &Item, info: &MeetingInfo, folder: i64, deleted: i64, junk: Option<i64>) -> Result<bool> {
    let store = host.store();
    let sent = |i: &Item| i.sent_at.unwrap_or(i.received_at);
    let mut latest = item.clone();
    let mut latest_time = sent(item);
    let mut doomed: Vec<Item> = Vec::new();
    let mut rows = meeting::messages_in(store, account, folder).await?;
    rows.sort_by_key(|(i, _)| (sent(i), i.id));
    for (row, m) in rows {
        if row.id == item.id || row.folder_id == deleted || Some(row.folder_id) == junk || !meeting::is_response_family(&row.item_class) || m.global_object_id != info.global_object_id {
            continue;
        }
        if !row.from_addr.eq_ignore_ascii_case(&item.from_addr) {
            continue;
        }
        if m.appointment_sequence < info.appointment_sequence {
            doomed.push(row);
        } else if m.appointment_sequence == info.appointment_sequence {
            if m.has_attachments || m.has_body {
                continue;
            }
            if latest_time < sent(&row) {
                if !info.has_attachments && !info.has_body {
                    doomed.push(latest.clone());
                    latest = row.clone();
                    latest_time = sent(&row);
                }
            } else {
                doomed.push(row);
            }
        }
    }
    let mut removed_self = false;
    for i in doomed {
        removed_self |= i.id == item.id;
        calendar::to_deleted(store, account, &i).await?;
    }
    Ok(removed_self)
}

/// The configuration the assistants hand to the booking engine for a resource: `AddNewRequestsTentatively` is
/// forced on for `AutoAccept` mailboxes whatever is stored.
pub(crate) fn booking_config(cfg: &CalendarConfiguration) -> CalendarConfiguration {
    let mut c = cfg.clone();
    c.add_new_requests_tentatively = true;
    c
}
