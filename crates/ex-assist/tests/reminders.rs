//! Reminder bookkeeping of recurring appointments (`Reminder.Adjust` / `Dismiss` / `Snooze`, `CalendarItem.CustomReminder`),
//! against a temp-dir store.

use chrono::{DateTime, TimeZone, Utc};
use ex_assist::reminders::{self, Change};
use ex_pim::{CalendarException, CalendarItem, Recurrence, RecurrencePattern, RecurrenceRange};
use ex_store::{Flags, FolderRole, NewItem, Store};

fn at(d: u32, h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, d, h, m, 0).unwrap()
}

/// A daily series from 2030-01-01 09:00 to 10:00 (UTC) with a 15 minute reminder.
fn daily(range: RecurrenceRange) -> CalendarItem {
    let mut c = CalendarItem { subject: "Standup".into(), start: Some(at(1, 9, 0)), end: Some(at(1, 10, 0)), reminder_minutes: Some(15), ..Default::default() };
    c.timezone = Some("UTC".into());
    c.recurrence = Some(Recurrence { pattern: RecurrencePattern::Daily, interval: 1, range, first_day_of_week: None });
    c
}

fn with_next(mut c: CalendarItem, t: DateTime<Utc>) -> CalendarItem {
    c.extra.insert(reminders::NEXT_TIME.into(), serde_json::json!(t.format("%Y-%m-%dT%H:%M:%SZ").to_string()));
    c
}

#[test]
fn adjust_points_a_new_series_at_the_next_reminder() {
    let c = daily(RecurrenceRange::NoEnd);
    // Jan 3 08:00: the reminder of Jan 3 09:00 (08:45) is the next one.
    assert_eq!(reminders::adjust(&c, at(3, 8, 0)), Change::Set { due_by: at(3, 9, 0), next_time: at(3, 8, 45) });
    // Jan 3 09:30: that occurrence is under way and its reminder was due: the next is Jan 4.
    assert_eq!(reminders::adjust(&c, at(3, 9, 30)), Change::Set { due_by: at(4, 9, 0), next_time: at(4, 8, 45) });
}

#[test]
fn adjust_rewrites_the_same_time_and_is_idempotent() {
    let c = daily(RecurrenceRange::NoEnd);
    let Change::Set { next_time, .. } = reminders::adjust(&c, at(3, 8, 0)) else { panic!() };
    // The reminder that is in step: `SetReminderTo` writes what is there, so the props do not change.
    let mut props = with_next(c, next_time).to_props();
    let c = CalendarItem::from_props(&props);
    assert!(!reminders::apply(&mut props, reminders::adjust(&c, at(3, 8, 0))));
    // Time passes without a dismissal: the due reminder stays due (Exchange moves nothing by the clock).
    assert_eq!(reminders::adjust(&c, at(3, 9, 30)), Change::Keep);
}

#[test]
fn adjust_leaves_old_reminders_pending_and_a_snooze_alone() {
    // A reminder of an earlier occurrence that nobody dismissed stays where it is.
    let c = with_next(daily(RecurrenceRange::NoEnd), at(1, 8, 45));
    assert_eq!(reminders::adjust(&c, at(3, 8, 0)), Change::Keep);
    // A time that is not the occurrence's own reminder time reads as a snooze (`SaveStateAsInitial`): kept.
    let c = with_next(daily(RecurrenceRange::NoEnd), at(3, 8, 55));
    assert_eq!(reminders::adjust(&c, at(3, 8, 56)), Change::Keep);
    // A snooze that reaches the next occurrence's reminder is replaced by it.
    let c = with_next(daily(RecurrenceRange::NoEnd), at(4, 8, 50));
    assert_eq!(reminders::adjust(&c, at(3, 9, 30)), Change::Set { due_by: at(4, 9, 0), next_time: at(4, 8, 45) });
}

#[test]
fn dismiss_moves_to_the_next_occurrence() {
    let c = with_next(daily(RecurrenceRange::NoEnd), at(3, 8, 45));
    assert_eq!(reminders::dismiss(&c, at(3, 8, 50)), Change::Set { due_by: at(4, 9, 0), next_time: at(4, 8, 45) });
    // Dismissed before it is due: the probe time is the stored one, the next occurrence still follows.
    assert_eq!(reminders::dismiss(&c, at(3, 8, 0)), Change::Set { due_by: at(4, 9, 0), next_time: at(4, 8, 45) });
}

#[test]
fn dismiss_skips_an_occurrence_without_reminder_and_uses_the_exceptions_minutes() {
    let mut c = with_next(daily(RecurrenceRange::NoEnd), at(3, 8, 45));
    c.exceptions.push(CalendarException { original_start: Some(at(4, 9, 0)), start: Some(at(4, 9, 0)), end: Some(at(4, 10, 0)), reminder_minutes: None, ..Default::default() });
    c.exceptions.push(CalendarException { original_start: Some(at(5, 9, 0)), start: Some(at(5, 11, 0)), end: Some(at(5, 12, 0)), reminder_minutes: Some(30), ..Default::default() });
    assert_eq!(reminders::dismiss(&c, at(3, 8, 50)), Change::Set { due_by: at(5, 11, 0), next_time: at(5, 10, 30) });
}

#[test]
fn dismiss_of_the_last_occurrence_parks_the_reminder_at_max_outlook_date() {
    let c = with_next(daily(RecurrenceRange::Count { occurrences: 3 }), at(3, 8, 45));
    let max = Utc.with_ymd_and_hms(4501, 1, 1, 0, 0, 0).unwrap();
    assert_eq!(reminders::dismiss(&c, at(3, 8, 50)), Change::Set { due_by: max, next_time: max });
}

#[test]
fn snooze_sets_the_time_unless_it_passes_the_next_reminder() {
    let c = with_next(daily(RecurrenceRange::NoEnd), at(3, 8, 45));
    let now = at(3, 8, 50);
    assert_eq!(reminders::snooze(&c, now, at(3, 9, 5)), Change::NextTime(at(3, 9, 5)));
    // Snoozed past the next occurrence's reminder: that is a dismissal.
    assert_eq!(reminders::snooze(&c, now, at(4, 9, 0)), Change::Set { due_by: at(4, 9, 0), next_time: at(4, 8, 45) });
    // A snooze that is not after the probe time changes nothing.
    assert_eq!(reminders::snooze(&c, now, at(3, 8, 40)), Change::Keep);
}

#[test]
fn apply_writes_the_props_the_protocols_read() {
    let mut props = serde_json::json!({"ReminderDismissed": true});
    assert!(reminders::apply(&mut props, Change::Set { due_by: at(4, 9, 0), next_time: at(4, 8, 45) }));
    assert_eq!(props["ReminderNextTime"], "2030-01-04T08:45:00Z");
    assert!(props.get("ReminderDismissed").is_none());
    assert!(!reminders::apply(&mut props, Change::Set { due_by: at(4, 9, 0), next_time: at(4, 8, 45) }));
    assert!(reminders::apply(&mut props, Change::NextTime(at(4, 9, 0))));
}

#[tokio::test]
async fn sync_account_adjusts_recurring_appointments_only() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let account = store.create_account("alice@contoso.test", "Alice", None).await.unwrap();
    let calendar = store.folder_by_role(account.id, FolderRole::Calendar).await.unwrap();
    let add = |c: CalendarItem| {
        let store = store.clone();
        async move {
            store
                .create_item(account.id, calendar.id, NewItem { item_class: "IPM.Appointment".into(), subject: c.subject.clone(), props: c.to_props(), flags: Flags::default(), keywords: Vec::new() })
                .await
                .unwrap()
        }
    };
    let series = add(daily(RecurrenceRange::NoEnd)).await;
    let mut single = daily(RecurrenceRange::NoEnd);
    single.recurrence = None;
    single.subject = "One-off".into();
    let single = add(single).await;

    let now = at(3, 8, 0);
    assert_eq!(reminders::sync_account(&store, account.id, now).await.unwrap(), 1);
    let item = store.item(account.id, series.id).await.unwrap();
    assert_eq!(item.props["ReminderNextTime"], "2030-01-03T08:45:00Z");
    assert_eq!(CalendarItem::from_props(&item.props).recurrence, daily(RecurrenceRange::NoEnd).recurrence);
    assert!(store.item(account.id, single.id).await.unwrap().props.get("ReminderNextTime").is_none());
    // A second pass finds everything in step.
    assert_eq!(reminders::sync_account(&store, account.id, now).await.unwrap(), 0);
}
