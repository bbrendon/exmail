//! The completion of a recurring task: Exchange's one-off copy and the advance of the master.
//!
//! Completing a recurring task with a next instance leaves a completed copy (the one-off,
//! not recurring) and moves the master to the next instance (status not started, new dates, `ChangeCount` + 1); without a next
//! instance the master is completed in place (a regular pattern is dropped, a regenerating one stays).

use chrono::{DateTime, Duration, Months, NaiveDate, Utc};
use ex_pim::{Recurrence, RecurrencePattern, RecurrenceRange, Task};
use serde_json::json;

/// The outcome of completing a recurring task.
pub struct Completion {
    /// The completed copy that is stored as a new item (absent when the master itself is completed).
    pub one_off: Option<Task>,
    /// What the master becomes.
    pub master: Task,
}

fn midnight(d: DateTime<Utc>) -> DateTime<Utc> {
    d.date_naive().and_hms_opt(0, 0, 0).map_or(d, |n| n.and_utc())
}

/// The first instance after `after` of a pattern that counts from the start of the series (`start`).
fn after_in_series(r: &Recurrence, start: DateTime<Utc>, after: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let rule = ex_cal::recur::rule_from_pim(r);
    // A series never has more than 999 occurrences; an open one is cut by the iterator's own limits.
    rule.iter_local(start.naive_utc(), None).take(100_000).map(|t| t.and_utc()).find(|t| *t > after)
}

fn add_units(r: &Recurrence, day: NaiveDate) -> Option<NaiveDate> {
    let n = r.interval.max(1);
    match r.pattern {
        RecurrencePattern::Daily => day.checked_add_signed(Duration::days(i64::from(n))),
        RecurrencePattern::Weekly { .. } => day.checked_add_signed(Duration::weeks(i64::from(n))),
        RecurrencePattern::MonthlyByDate { .. } | RecurrencePattern::MonthlyByWeekday { .. } => day.checked_add_months(Months::new(n)),
        RecurrencePattern::YearlyByDate { .. } | RecurrencePattern::YearlyByWeekday { .. } => day.checked_add_months(Months::new(n.saturating_mul(12))),
    }
}

/// The next instance of the series of `t` (None: no more instances).
pub fn next_instance(start: Option<DateTime<Utc>>, due: Option<DateTime<Utc>>, complete: Option<DateTime<Utc>>, r: &Recurrence, regenerates: bool, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if regenerates {
        // Lab: a regenerating series with a numbered range of one still has a next instance after the completion date (the master
        // then stops recurring, `UpdateMaster`).
        let base = midnight(complete.unwrap_or(now));
        let next = add_units(r, base.date_naive())?;
        return next.and_hms_opt(0, 0, 0).map(|n| n.and_utc());
    }
    let first = start.or(due).unwrap_or_else(|| midnight(now));
    let base = start.or(due).unwrap_or(now);
    after_in_series(r, first, base)
}

fn whole_days(start: Option<DateTime<Utc>>, due: Option<DateTime<Utc>>) -> i64 {
    match (start, due) {
        (Some(s), Some(d)) => (d.date_naive() - s.date_naive()).num_days(),
        _ => 0,
    }
}

/// The master after an instance went by: not started, at the next instance.
fn advance_master(mut m: Task, old: &Task, next: DateTime<Utc>) -> Task {
    m.complete = false;
    m.completed_at = None;
    m.extra.insert("ewsStatus".into(), json!("NotStarted"));
    m.extra.insert("ewsPercentComplete".into(), json!(0));
    m.start = old.start.map(|_| next);
    m.due = Some(next + Duration::days(whole_days(old.start, old.due)));
    if let Some(r) = old.recurrence.as_ref()
        && let RecurrenceRange::Count { occurrences } = r.range
    {
        if occurrences.saturating_sub(1) <= 1 {
            m.recurrence = None;
            m.regenerate = false;
        } else if let Some(x) = m.recurrence.as_mut() {
            x.range = RecurrenceRange::Count { occurrences: occurrences - 1 };
        }
    }
    if m.actual_work.is_some() {
        m.actual_work = Some(0);
    }
    if m.total_work.is_some() {
        m.total_work = Some(0);
    }
    // The reminder that was set moves with the due date; one that was not set stays off.
    m.reminder_off = old.reminder_off;
    if old.reminder.is_some()
        && !old.reminder_off
        && let (Some(r), Some(od), Some(nd)) = (old.reminder, old.due, m.due)
    {
        m.reminder = Some(r + Duration::days((nd.date_naive() - od.date_naive()).num_days()));
    }
    m.change_count = old.change_count.max(1) + 1;
    m
}

/// Completing `completed` (the edited task, already completed as a single) whose state before the edit was `old`.
/// None: the task does not recur or was already complete.
pub fn complete(old: &Task, completed: &Task, now: DateTime<Utc>) -> Option<Completion> {
    let rec = old.recurrence.as_ref()?;
    if old.complete || !completed.complete || completed.recurrence.is_none() {
        return None;
    }
    let done = completed.completed_at;
    match next_instance(old.start, old.due, done, rec, old.regenerate, now) {
        None => {
            let mut master = completed.clone();
            // The last instance of a regular pattern clears the recurrence; a regenerating one keeps it.
            if !old.regenerate {
                master.recurrence = None;
                master.regenerate = false;
            }
            Some(Completion { one_off: None, master })
        }
        Some(next) => {
            let mut one_off = completed.clone();
            // A regenerating pattern's copy has no recurrence; a regular one is not "recurring" either.
            one_off.recurrence = None;
            one_off.regenerate = false;
            // Lab: the completed copy is saved after `UpdateMaster` reset the master's `FlagStatus` (`SetStatusInternal`), so it
            // is completed but not flagged complete; only a task completed as a single one has FlagStatus Complete.
            one_off.extra.insert("ewsFlagStatus".into(), json!("NotFlagged"));
            let master = advance_master(completed.clone(), old, next);
            Some(Completion { one_off: Some(one_off), master })
        }
    }
}

/// Deleting the current occurrence: the master moves to the next instance. Err: it cannot (not recurring, regenerating, or
/// the last instance).
pub fn delete_current(t: &Task, now: DateTime<Utc>) -> Result<Task, ()> {
    let Some(rec) = t.recurrence.as_ref().filter(|_| !t.regenerate) else { return Err(()) };
    let next = next_instance(t.start, t.due, None, rec, false, now).ok_or(())?;
    let mut m = t.clone();
    m.complete = false;
    m.completed_at = None;
    m.extra.insert("ewsStatus".into(), json!("NotStarted"));
    m.extra.insert("ewsPercentComplete".into(), json!(0));
    if t.start.is_some() {
        m.start = Some(next);
    }
    m.due = Some(next + Duration::days(whole_days(t.start, t.due)));
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ex_pim::{Recurrence, RecurrencePattern, RecurrenceRange};

    fn day(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        NaiveDate::from_ymd_opt(y, m, d).unwrap().and_hms_opt(0, 0, 0).unwrap().and_utc()
    }

    fn daily(range: RecurrenceRange, interval: u32) -> Recurrence {
        Recurrence { pattern: RecurrencePattern::Daily, interval, range, first_day_of_week: None }
    }

    fn task(rec: Recurrence, regen: bool) -> Task {
        Task { subject: "t".into(), start: Some(day(2027, 3, 1)), due: Some(day(2027, 3, 1)), recurrence: Some(rec), regenerate: regen, ..Default::default() }
    }

    fn done(t: &Task, at: DateTime<Utc>) -> Task {
        let mut c = t.clone();
        c.complete = true;
        c.completed_at = Some(at);
        c
    }

    #[test]
    fn numbered_daily_leaves_a_one_off_and_counts_down() {
        let t = task(daily(RecurrenceRange::Count { occurrences: 5 }, 1), false);
        let c = complete(&t, &done(&t, day(2026, 12, 8)), day(2026, 12, 8)).unwrap();
        let (one, master) = (c.one_off.unwrap(), c.master);
        assert!(one.complete && one.recurrence.is_none());
        assert!(!master.complete);
        assert_eq!((master.start, master.due), (Some(day(2027, 3, 2)), Some(day(2027, 3, 2))));
        assert_eq!(master.recurrence.unwrap().range, RecurrenceRange::Count { occurrences: 4 });
        assert_eq!(master.change_count, 2);
    }

    #[test]
    fn regenerating_counts_from_the_completion_date() {
        let t = task(daily(RecurrenceRange::NoEnd, 2), true);
        let c = complete(&t, &done(&t, day(2026, 12, 8)), day(2026, 12, 8)).unwrap();
        assert_eq!(c.master.due, Some(day(2026, 12, 10)));
        assert!(c.master.recurrence.is_some());
    }

    #[test]
    fn a_regenerating_series_of_one_still_advances_and_the_copy_is_not_flagged_complete() {
        let t = task(daily(RecurrenceRange::Count { occurrences: 1 }, 1), true);
        let c = complete(&t, &done(&t, day(2026, 12, 8)), day(2026, 12, 8)).unwrap();
        let (one, master) = (c.one_off.expect("a copy"), c.master);
        assert!(one.complete && one.extra.get("ewsFlagStatus").and_then(|v| v.as_str()) == Some("NotFlagged"));
        assert!(!master.complete && master.recurrence.is_none());
        assert_eq!(master.due, Some(day(2026, 12, 9)));
    }

    #[test]
    fn the_last_instance_completes_the_master_in_place() {
        let t = task(daily(RecurrenceRange::Count { occurrences: 1 }, 1), false);
        let c = complete(&t, &done(&t, day(2026, 12, 8)), day(2026, 12, 8)).unwrap();
        assert!(c.one_off.is_none() && c.master.complete && c.master.recurrence.is_none());
    }

    #[test]
    fn deleting_the_current_occurrence_moves_on() {
        let t = task(daily(RecurrenceRange::NoEnd, 1), false);
        assert_eq!(delete_current(&t, day(2026, 12, 8)).unwrap().due, Some(day(2027, 3, 2)));
        let last = task(daily(RecurrenceRange::Count { occurrences: 1 }, 1), false);
        assert!(delete_current(&last, day(2026, 12, 8)).is_err());
    }
}
