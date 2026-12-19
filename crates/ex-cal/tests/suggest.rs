//! `ex_cal::suggest`: the meeting suggestions of Exchange's `MeetingSuggester` (rating, quality, filtering, working hours).

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use ex_cal::suggest::{Attendee, Kind, Options, Quality, WorkHours, suggest};
use std::sync::Arc;

fn utc_hours(days: u8, start: u16, end: u16) -> WorkHours {
    WorkHours::new(days, start, end, Arc::new(|t| t.naive_utc())).unwrap()
}

const WEEKDAYS: u8 = 0b0111110;

/// Monday 2030-01-07 .. Tuesday 2030-01-08 in UTC.
fn window() -> (DateTime<Utc>, DateTime<Utc>, NaiveDate) {
    (Utc.with_ymd_and_hms(2030, 1, 7, 0, 0, 0).unwrap(), Utc.with_ymd_and_hms(2030, 1, 9, 0, 0, 0).unwrap(), NaiveDate::from_ymd_opt(2030, 1, 7).unwrap())
}

fn day_start(d: NaiveDate) -> DateTime<Utc> {
    d.and_hms_opt(0, 0, 0).unwrap().and_utc()
}

fn merged(busy: &[(usize, usize, char)]) -> String {
    let mut v = vec!['0'; 96];
    for (a, b, c) in busy {
        for s in v.iter_mut().take(*b).skip(*a) {
            *s = *c;
        }
    }
    v.into_iter().collect()
}

fn run(attendees: &[Attendee], o: &Options) -> Vec<ex_cal::suggest::DayResult> {
    let (from, to, first) = window();
    suggest(from, to, first, &day_start, attendees, o, Utc.with_ymd_and_hms(2029, 1, 1, 0, 0, 0).unwrap(), None)
}

fn attendee(kind: Kind, busy: &[(usize, usize, char)]) -> Attendee {
    Attendee { kind, exclude_conflict: false, merged: merged(busy), work: utc_hours(WEEKDAYS, 480, 1020) }
}

#[test]
fn everybody_free_gives_the_working_hours_only() {
    let days = run(&[attendee(Kind::Organizer, &[]), attendee(Kind::Required, &[])], &Options::default());
    assert_eq!(days.len(), 2);
    let d = &days[0];
    assert_eq!(d.quality, Quality::Excellent);
    // 60 minute meetings in 8:00-17:00: starts from 8:00 to 16:00; no non-working hours (MaximumNonWorkHourResultsByDay 0).
    assert_eq!(d.suggestions.len(), 17);
    assert!(d.suggestions.iter().all(|s| s.is_work_time && s.quality == Quality::Excellent));
    let starts: Vec<_> = d.suggestions.iter().map(|s| s.start.format("%H:%M").to_string()).collect();
    assert_eq!((starts.first().map(String::as_str), starts.last().map(String::as_str)), (Some("08:00"), Some("16:00")));
}

#[test]
fn a_busy_attendee_takes_the_slots_away_or_lowers_them() {
    // The second attendee is busy 10:00-12:00 (slots 20..24): meetings overlapping it are Poor (weighted conflict >= 50 %) or
    // Fair/Good when only half is covered, and all are dropped below the minimum quality Fair.
    let a = [attendee(Kind::Organizer, &[]), attendee(Kind::Required, &[(20, 24, '2')])];
    let d = &run(&a, &Options::default())[0];
    let at = |h: &str| d.suggestions.iter().find(|s| s.start.format("%H:%M").to_string() == h);
    assert!(at("10:00").is_none() && at("10:30").is_none() && at("11:00").is_none());
    assert_eq!(at("08:00").unwrap().quality, Quality::Excellent);
    // 9:30-10:30: half of one of two required attendees is busy: weighted 0.25 -> Good (the threshold is 25 %), rated below the free times.
    assert_eq!(at("09:30").unwrap().quality, Quality::Good);
    assert!(at("09:30").unwrap().rating > at("09:00").unwrap().rating);
    // 9:00-10:00 is free.
    assert_eq!(at("09:00").unwrap().quality, Quality::Excellent);
    // With the minimum quality Poor everything stays, the conflicting times rated worse (sorted last).
    let all = &run(&a, &Options { min_quality: Quality::Poor, ..Options::default() })[0];
    assert_eq!(all.suggestions.len(), 17);
    let pos = |h: &str| all.suggestions.iter().position(|s| s.start.format("%H:%M").to_string() == h).unwrap();
    assert!(pos("10:00") > pos("12:00"));
    assert_eq!(all.suggestions[pos("10:00")].quality, Quality::Poor);
    assert_eq!(all.quality, Quality::Excellent);
}

#[test]
fn working_time_is_the_organizers_and_non_working_results_are_limited() {
    let o = Options { max_non_work_results_per_day: 2, meeting_duration: 30, ..Options::default() };
    let d = &run(&[attendee(Kind::Organizer, &[])], &o)[0];
    let off: Vec<_> = d.suggestions.iter().filter(|s| !s.is_work_time).collect();
    assert_eq!(off.len(), 2);
    // Outside the hours the rating carries the inconvenience (half an hour away is better than the middle of the night).
    assert!(d.suggestions.iter().all(|s| s.start.format("%H:%M").to_string() != "03:00"));
    let near: Vec<_> = off.iter().map(|s| s.start.format("%H:%M").to_string()).collect();
    assert_eq!(near, ["07:30", "17:00"]);
    // Only the organizer decides: a required attendee with other hours does not change it.
    let mut other = attendee(Kind::Required, &[]);
    other.work = utc_hours(WEEKDAYS, 0, 120);
    let d2 = &run(&[attendee(Kind::Organizer, &[]), other], &o)[0];
    assert!(d2.suggestions.iter().filter(|s| s.is_work_time).all(|s| (480..1020).contains(&(s.start.format("%H").to_string().parse::<i64>().unwrap() * 60))));
}

#[test]
fn no_data_attendees_do_not_count_and_excluded_conflicts_are_dropped() {
    let mut nodata = attendee(Kind::Required, &[]);
    nodata.merged = String::new();
    let d = &run(&[attendee(Kind::Organizer, &[]), nodata], &Options::default())[0];
    assert_eq!((d.suggestions.len(), d.quality), (17, Quality::Excellent));
    // A required attendee that excludes conflicts: busy 10:00-12:00 removes those starts even at the lowest minimum quality.
    let mut strict = attendee(Kind::Required, &[(20, 24, '2')]);
    strict.exclude_conflict = true;
    let o = Options { min_quality: Quality::Poor, ..Options::default() };
    let d = &run(&[attendee(Kind::Organizer, &[]), strict.clone()], &o)[0];
    let rating = |h: &str| d.suggestions.iter().find(|s| s.start.format("%H:%M").to_string() == h).unwrap().rating;
    assert_eq!(rating("10:00"), -1);
    assert!(rating("09:00") >= 0);
    // With the default minimum quality they are gone.
    let d = &run(&[attendee(Kind::Organizer, &[]), strict], &Options::default())[0];
    assert!(d.suggestions.iter().all(|s| s.rating >= 0 && s.start.format("%H:%M").to_string() != "10:00"));
}

#[test]
fn slots_before_now_are_not_offered_and_the_current_meeting_comes_first() {
    let (from, to, first) = window();
    let now = Utc.with_ymd_and_hms(2030, 1, 7, 13, 0, 0).unwrap();
    let a = [attendee(Kind::Organizer, &[])];
    let current = Utc.with_ymd_and_hms(2030, 1, 7, 9, 0, 0).unwrap();
    let d = &suggest(from, to, first, &day_start, &a, &Options::default(), now, Some(current))[0];
    assert_eq!(d.suggestions[0].start, current);
    assert!(d.suggestions[1..].iter().all(|s| s.start >= now));
    let d = &suggest(from, to, first, &day_start, &a, &Options::default(), now, None)[0];
    assert_eq!(d.suggestions.first().map(|s| s.start), Some(now));
}

#[test]
fn a_mailbox_without_working_hours_is_working_time_all_day() {
    let mut a = attendee(Kind::Organizer, &[]);
    a.work = WorkHours::unrestricted();
    let d = &run(&[a], &Options { meeting_duration: 30, max_results_per_day: 48, ..Options::default() })[0];
    assert_eq!(d.suggestions.len(), 48);
    assert!(d.suggestions.iter().all(|s| s.is_work_time));
    // Invalid hours are refused (the original then uses these).
    assert!(WorkHours::new(2, 600, 500, Arc::new(|t| t.naive_utc())).is_none());
    let _ = Duration::minutes(1);
}

#[test]
fn options_are_validated_like_suggestions_view_options() {
    assert!(Options::default().validate().is_ok());
    for bad in [Options { good_threshold: 0, ..Options::default() }, Options { good_threshold: 50, ..Options::default() }, Options { max_results_per_day: 49, ..Options::default() },
        Options { max_non_work_results_per_day: 49, ..Options::default() }, Options { meeting_duration: 29, ..Options::default() }, Options { meeting_duration: 1441, ..Options::default() }]
    {
        assert!(bad.validate().is_err());
    }
}
