//! Reminder bookkeeping of recurring appointments: `ReminderNextTime` (PidLidReminderSignalTime) of a series' master.
//!
//! What Exchange SE has server side (`analysis/raw/decompiled`):
//!
//! * `Microsoft.Exchange.Data.Storage.Reminder` and its calendar subclass `CalendarItem.CustomReminder` keep the
//!   reminder state of an item: `ReminderIsSet`, `ReminderDueBy` and `ReminderNextTime`. Of a series the master's
//!   `ReminderNextTime` is the next reminder that is due: `Reminder.Adjust` runs when the item is saved
//!   (`Reminder.Adjust(StoreObject)`, called from the before-save rules), `Dismiss` and `Snooze` are what
//!   `PerformReminderAction` calls. Nothing in Exchange moves a series' signal time because time passes; it is moved
//!   when the item is saved, dismissed or snoozed.
//! * `Assistants.Reminders.RemindersAssistant` is not that bookkeeping: it is an event based assistant that turns
//!   `EventTimeBasedInboxReminders` of calendar items into `IPM.Note.Reminder.Event` mails (`ReminderMessageManager`,
//!   store timers), writes the daily agenda mail (`AgendaMailTimerEventProcessor`) and returns scheduled messages
//!   (`ScheduledFolderTimerEventProcessor`, in `ex-owa`). exmail has no `EventTimeBasedInboxReminders` property
//!   (no client of an on-premises Exchange sets it), so its mails are not produced. Reminder pop-ups are not
//!   pushed: Outlook, OWA and EWS clients read `ReminderNextTime` (the Reminders search folder, `GetReminders`).
//!
//! This module ports the state machine ([`adjust`], [`dismiss`], [`snooze`]) over exmail's JSON item model, and
//! [`run`] applies `Adjust` to the recurring appointments of every mailbox when their calendar changes, so a series edited through any protocol has its signal time at the right occurrence. exmail's props:
//! `ReminderNextTime` (an ISO instant on the master), `ReminderDismissed` and `ReminderSnoozedTo` (a single
//! appointment, read by `ex-ews` / `ex-owa`); a non-recurring appointment is left to those.

use chrono::{DateTime, Duration, TimeZone, Utc};
use ex_cal::series::Occurrence;
use ex_pim::CalendarItem;
use ex_store::{ChangeEvent, Flags, Item, Store};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::time::Duration as StdDuration;
use tokio::sync::broadcast;
use tracing::{debug, warn};

/// Stored form of `InternalSchema.ReminderNextTime`.
pub const NEXT_TIME: &str = "ReminderNextTime";
const DISMISSED: &str = "ReminderDismissed";
/// `Reminder.DefaultMinutesBeforeStart`, `MarkerForDefaultMinutesBeforeStart`, `MinutesBeforeStartMax`.
const DEFAULT_MINUTES: i64 = 15;
const MARKER_MINUTES: i64 = 1_525_252_321;
const MAX_MINUTES: i64 = 2_629_800;
/// How far `GetAdjacentOccurrence` is made to look: a year back, five years ahead (Exchange iterates without a bound).
const LOOK_BACK: i64 = 400;
const LOOK_AHEAD: i64 = 5 * 366;
const MAX_OCCURRENCES: usize = 2000;
/// A sweep of every mailbox at this interval catches a snooze that outlived the next reminder.
const SWEEP: StdDuration = StdDuration::from_secs(3600);

/// `Reminder.MaxOutlookDateUtc`: what an exhausted series' `ReminderNextTime` is set to.
fn max_outlook() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(4501, 1, 1, 0, 0, 0).unwrap()
}

fn normalize(minutes: i64) -> i64 {
    if minutes != MARKER_MINUTES && (0..=MAX_MINUTES).contains(&minutes) { minutes } else { DEFAULT_MINUTES }
}

/// `Reminder.ReminderInfo`: the reminder of one occurrence (or of the appointment itself).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Info {
    due_by: DateTime<Utc>,
    next_time: DateTime<Utc>,
    /// `OccurrenceReminderInfo.originalStartTime`; `None` for the exhausted-series marker.
    original: Option<DateTime<Utc>>,
}

/// What a reminder operation does to the item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    /// Nothing to write.
    Keep,
    /// `Reminder.SetReminderTo(info)`: `ReminderIsSet` true, `ReminderDueBy` and `ReminderNextTime` of the info.
    Set { due_by: DateTime<Utc>, next_time: DateTime<Utc> },
    /// `SetReminderTo(null)`: `ReminderIsSet` false.
    Off,
    /// Only `ReminderNextTime` moves (a snooze).
    NextTime(DateTime<Utc>),
}

fn parse(v: &Value) -> Option<DateTime<Utc>> {
    let s = v.as_str()?.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| n.and_utc())
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// `Reminder.ReminderNextTime` of the item.
pub fn next_time_of(c: &CalendarItem) -> Option<DateTime<Utc>> {
    c.extra.get(NEXT_TIME).and_then(parse)
}

fn is_set(c: &CalendarItem) -> bool {
    c.reminder_minutes.is_some()
}

/// `OccurrenceToReminderInfo`: the reminder of an occurrence, `None` when it has none
/// (`GetOccurrenceProperty(ReminderIsSet / ReminderMinutesBeforeStart, master's value)`).
fn occurrence_info(c: &CalendarItem, o: &Occurrence) -> Option<Info> {
    let minutes = match o.exception {
        Some(i) => c.exceptions.get(i).and_then(|e| e.reminder_minutes)?,
        None => c.reminder_minutes?,
    };
    let next_time = o.start - Duration::minutes(normalize(i64::from(minutes)));
    Some(Info { due_by: o.start, next_time, original: Some(o.original_start) })
}

/// The occurrences around `at`, in start order.
fn occurrences(c: &CalendarItem, at: DateTime<Utc>) -> Vec<Occurrence> {
    let mut back = ex_cal::series::expand_limited(c, at - Duration::days(LOOK_BACK), at, MAX_OCCURRENCES);
    let ahead = ex_cal::series::expand_limited(c, at, at + Duration::days(LOOK_AHEAD), MAX_OCCURRENCES);
    for o in ahead {
        if !back.iter().any(|b| b.original_start == o.original_start) {
            back.push(o);
        }
    }
    back.sort_by_key(|o| o.start);
    back
}

/// `CustomReminder.GetPosition`: -1 over, 0 reminder due (or the occurrence under way), 1 reminder still to come.
fn position(info: &Info, o: &Occurrence, moment: DateTime<Utc>) -> i32 {
    if o.end < moment {
        -1
    } else if info.next_time <= moment {
        0
    } else {
        1
    }
}

/// `CustomReminder.GetPertinentItemInfo`: the most recent occurrence whose reminder is due at `at`.
fn pertinent(c: &CalendarItem, at: DateTime<Utc>) -> Option<Info> {
    if !is_set(c) {
        return None;
    }
    if c.recurrence.is_none() {
        let start = c.start?;
        let next_time = start - Duration::minutes(normalize(i64::from(c.reminder_minutes?)));
        return (next_time <= at).then_some(Info { due_by: start, next_time, original: None });
    }
    occurrences(c, at).iter().rev().find_map(|o| {
        let info = occurrence_info(c, o)?;
        (position(&info, o, at) <= 0).then_some(info)
    })
}

/// `CustomReminder.GetNextPertinentItemInfo`: the first occurrence whose reminder is still to come at `at`; of an
/// exhausted series the `MaxOutlookDate` marker.
fn next_pertinent(c: &CalendarItem, at: DateTime<Utc>) -> Option<Info> {
    if !is_set(c) {
        return None;
    }
    if c.recurrence.is_none() {
        let start = c.start?;
        let next_time = start - Duration::minutes(normalize(i64::from(c.reminder_minutes?)));
        return (next_time > at).then_some(Info { due_by: start, next_time, original: None });
    }
    let found = occurrences(c, at).iter().find_map(|o| {
        let info = occurrence_info(c, o)?;
        (position(&info, o, at) == 1).then_some(info)
    });
    found.or(Some(Info { due_by: max_outlook(), next_time: max_outlook(), original: None }))
}

fn change_to(info: Option<Info>) -> Change {
    match info {
        Some(i) => Change::Set { due_by: i.due_by, next_time: i.next_time },
        None => Change::Off,
    }
}

/// `Reminder.GetProbeTime`: the later of `now` and `ReminderNextTime` (the end of time without one).
fn probe(now: DateTime<Utc>, next: Option<DateTime<Utc>>) -> DateTime<Utc> {
    let t = next.unwrap_or(DateTime::<Utc>::MAX_UTC);
    if now > t { now } else { t }
}

/// `Reminder.Dismiss(actualizationTime)`: the reminder moves to the next occurrence after the one that is due.
pub fn dismiss(c: &CalendarItem, now: DateTime<Utc>) -> Change {
    let at = probe(now, next_time_of(c));
    change_to(next_pertinent(c, at))
}

/// `Reminder.Snooze(actualizationTime, snoozeTime)`: a snooze before the next occurrence's reminder sets the time,
/// one past it dismisses (the next occurrence's reminder wins); one not after the probe time does nothing.
pub fn snooze(c: &CalendarItem, now: DateTime<Utc>, snooze_time: DateTime<Utc>) -> Change {
    let at = probe(now, next_time_of(c));
    if at >= snooze_time {
        return Change::Keep;
    }
    match next_pertinent(c, at) {
        Some(n) if n.next_time <= snooze_time => dismiss(c, now),
        _ => Change::NextTime(snooze_time),
    }
}

/// `Reminder.Adjust(actualizationTime)`, run by Exchange when the item is saved: where `ReminderNextTime` has to point
/// after the recurrence, start or reminder minutes changed. `lastSetTo` (`SaveStateAsInitial`) is the occurrence that
/// `ReminderNextTime` pointed at when the item was loaded.
pub fn adjust(c: &CalendarItem, now: DateTime<Utc>) -> Change {
    if !is_set(c) {
        return Change::Keep;
    }
    // `CustomReminder.Adjust`: an item whose end is before its start is not touched.
    if c.start.zip(c.end).is_some_and(|(s, e)| s > e) {
        return Change::Keep;
    }
    let pert = pertinent(c, now);
    let next = next_pertinent(c, now);
    let reminder_next = next_time_of(c);
    let last = reminder_next.and_then(|t| pertinent(c, t));
    let chosen = match (reminder_next, last, pert) {
        (Some(rn), Some(last), Some(pert)) => {
            if next.is_some_and(|n| rn >= n.next_time) {
                next
            } else if rn >= pert.next_time {
                if pert.original == last.original {
                    if last.next_time != pert.next_time || last.due_by != pert.due_by { Some(pert) } else { None }
                } else {
                    next
                }
            } else {
                None
            }
        }
        _ => next.or(pert),
    };
    match chosen {
        Some(i) => Change::Set { due_by: i.due_by, next_time: i.next_time },
        None => Change::Keep,
    }
}

/// Writes a [`Change`] into an item's props; whether anything differs.
pub fn apply(props: &mut Value, change: Change) -> bool {
    let Some(map) = props.as_object_mut() else { return false };
    set_props(map, change)
}

fn set_props(map: &mut Map<String, Value>, change: Change) -> bool {
    let before = map.clone();
    match change {
        Change::Keep => {}
        Change::Set { next_time, .. } | Change::NextTime(next_time) => {
            map.insert(NEXT_TIME.into(), json!(stamp(next_time)));
            if matches!(change, Change::Set { .. }) {
                map.remove(DISMISSED);
            }
        }
        Change::Off => {
            map.insert(DISMISSED.into(), json!(true));
        }
    }
    *map != before
}

/// Applies `Adjust` to the recurring appointments of one mailbox; the number of items written. Public so tests and other
/// callers can run the assistant's work directly.
pub async fn sync_account(store: &Store, account: i64, now: DateTime<Utc>) -> crate::Result<usize> {
    let mut written = 0;
    for folder in store.folders(account).await? {
        if folder.deleted || !folder.folder_class.to_ascii_lowercase().starts_with("ipf.appointment") {
            continue;
        }
        for item in store.items(account, folder.id).await? {
            if item.blob.is_some() || item.flags.contains(Flags::ASSOCIATED) || !crate::calendar::is_calendar_class(&item.item_class) {
                continue;
            }
            if let Some(props) = adjusted(&item, now) {
                match store.update_props(account, item.id, &item.subject, &props).await {
                    Ok(_) => written += 1,
                    Err(e) => warn!(account, item = item.id, error = %e, "RemindersAssistant could not save an item"),
                }
            }
        }
    }
    Ok(written)
}

/// The props of a recurring appointment after `Adjust`; `None` when nothing changes.
fn adjusted(item: &Item, now: DateTime<Utc>) -> Option<Value> {
    if !item.props.get("recurrence").is_some_and(Value::is_object) {
        return None;
    }
    let cal = CalendarItem::from_props(&item.props);
    let change = adjust(&cal, now);
    let mut props = item.props.clone();
    apply(&mut props, change).then_some(props)
}

/// Runs the assistant until the store's change feed closes. The server spawns this once.
///
/// Exchange adjusts a reminder when its item is saved; exmail sees saves as store change events, so the assistant
/// adjusts a mailbox's recurring appointments when its calendar changes, once at start and every hour.
pub async fn run(store: Store) -> crate::Result<()> {
    let mut rx = store.subscribe();
    sweep(&store).await;
    loop {
        let mut accounts: HashSet<i64> = HashSet::new();
        match tokio::time::timeout(SWEEP, rx.recv()).await {
            Err(_) | Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                sweep(&store).await;
                continue;
            }
            Ok(Err(broadcast::error::RecvError::Closed)) => return Ok(()),
            Ok(Ok(ev)) => {
                if interesting(&store, ev).await {
                    accounts.insert(ev.account_id);
                }
            }
        }
        // Coalesce the burst of one import or sync; capped so a steady stream cannot postpone the work.
        for _ in 0..32 {
            match tokio::time::timeout(StdDuration::from_millis(150), rx.recv()).await {
                Ok(Ok(ev)) => {
                    if interesting(&store, ev).await {
                        accounts.insert(ev.account_id);
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    sweep(&store).await;
                    accounts.clear();
                    break;
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => return Ok(()),
                Err(_) => break,
            }
        }
        for account in accounts {
            match sync_account(&store, account, Utc::now()).await {
                Ok(n) if n > 0 => debug!(account, items = n, "RemindersAssistant adjusted reminders"),
                Ok(_) => {}
                Err(e) => warn!(account, error = %e, "RemindersAssistant failed"),
            }
        }
    }
}

async fn sweep(store: &Store) {
    match store.accounts().await {
        Ok(accounts) => {
            for a in accounts {
                if let Err(e) = sync_account(store, a.id, Utc::now()).await {
                    warn!(account = a.id, error = %e, "RemindersAssistant failed");
                }
            }
        }
        Err(e) => warn!(error = %e, "RemindersAssistant could not list the mailboxes"),
    }
}

/// An appointment folder changed. The assistant's own writes land in the same folders; they are idempotent (a second
/// `Adjust` of an adjusted item changes nothing), so the echo ends after one more pass.
async fn interesting(store: &Store, ev: ChangeEvent) -> bool {
    let Some(folder_id) = ev.folder_id else { return false };
    match store.folder(ev.account_id, folder_id).await {
        Ok(f) => f.folder_class.to_ascii_lowercase().starts_with("ipf.appointment"),
        Err(_) => false,
    }
}
