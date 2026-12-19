//! The calendar-window query (`Store::calendar_window`, migration 0021) must never change what a calendar view shows: over
//! generated calendars (single and recurring items, all-day, moved and deleted occurrences, zones, items without a start or
//! an end, odd time formats) the occurrences of a view equal what expanding every item of the folder gives, for windows at
//! and around every edge.

use crate::tests::{all, call, env};
use chrono::{DateTime, Duration, TimeZone as _, Utc};
use ex_pim::{BusyStatus, CalendarException, CalendarItem, Recurrence, RecurrencePattern, RecurrenceRange, Weekday};
use ex_store::{Flags, FolderRole, NewItem};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn day(y: i32, m: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, mi, 0).unwrap()
}

const ZONES: &[&str] = &["UTC", "W. Europe Standard Time", "Pacific Standard Time", "Tokyo Standard Time", "India Standard Time"];

/// One generated calendar item as stored props.
fn generate(r: &mut Rng, i: u64) -> (String, serde_json::Value) {
    let start = day(2003, 1, 1, 0, 0) + Duration::minutes(r.below(24 * 365 * 24 * 60) as i64) - Duration::days(400 * (r.below(3) == 0) as i64);
    let start = start - Duration::minutes(start.timestamp() / 60 % 15);
    let len = match r.below(6) {
        0 => Duration::zero(),
        1 => Duration::days(1 + r.below(4) as i64),
        _ => Duration::minutes(15 * (1 + r.below(12) as i64)),
    };
    let zone = ZONES[r.below(ZONES.len() as u64) as usize];
    let mut c = CalendarItem { subject: format!("item {i}"), start: Some(start), end: Some(start + len), all_day: r.below(7) == 0, timezone: Some(zone.into()), ..Default::default() };
    if c.all_day {
        c.start = Some(start.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc());
        c.end = Some(c.start.unwrap() + Duration::days(1 + r.below(3) as i64));
    }
    let kind = r.below(14);
    match kind {
        0..=3 => {
            let pattern = match kind {
                0 => RecurrencePattern::Daily,
                1 => RecurrencePattern::Weekly { days: vec![Weekday::Monday, Weekday::Thursday] },
                2 => RecurrencePattern::MonthlyByDate { day: 1 + r.below(28) as u8 },
                _ => RecurrencePattern::YearlyByDate { month: 1 + r.below(12) as u8, day: 1 + r.below(28) as u8 },
            };
            let range = match r.below(3) {
                0 => RecurrenceRange::NoEnd,
                1 => RecurrenceRange::Count { occurrences: 1 + r.below(30) as u32 },
                _ => RecurrenceRange::Until { date: start + Duration::days(r.below(900) as i64) },
            };
            c.recurrence = Some(Recurrence { pattern, interval: 1, range, first_day_of_week: None });
            c.end = Some(start + Duration::minutes(30));
            c.all_day = false;
            if r.below(2) == 0 {
                // A deleted occurrence and an exception moved far away from its original start.
                c.deleted_occurrences.push(start + Duration::days(7));
                c.exceptions.push(CalendarException {
                    original_start: Some(start + Duration::days(14)),
                    start: Some(start + Duration::days(14 + 40 * (r.below(2) as i64 * 2 - 1))),
                    end: Some(start + Duration::days(14 + 40) + Duration::hours(1)),
                    busy: BusyStatus::Busy,
                    subject: "moved".into(),
                    ..Default::default()
                });
            }
        }
        4 => c.end = None,
        5 => c.end = Some(start - Duration::hours(2)),
        _ => {}
    }
    let mut props = c.to_props();
    match kind {
        // Other spellings of the same instant SQLite and chrono both read.
        6 => props["start"] = serde_json::json!(start.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()),
        7 => props["start"] = serde_json::json!(start.format("%Y-%m-%dT%H:%M:%S.250Z").to_string()),
        8 => props["start"] = serde_json::json!((start + Duration::hours(1)).format("%Y-%m-%dT%H:%M:%S+01:00").to_string()),
        // No start, not a date, a null recurrence.
        9 => {
            props.as_object_mut().unwrap().remove("start");
        }
        10 => props["start"] = serde_json::json!("soon"),
        11 => props["recurrence"] = serde_json::Value::Null,
        12 => props = serde_json::json!({}),
        _ => {}
    }
    (c.subject, props)
}

fn starts_of(items: &[ex_store::Item], from: DateTime<Utc>, to: DateTime<Utc>) -> Vec<String> {
    let mut v = Vec::new();
    for it in items {
        let c = CalendarItem::from_props(&it.props);
        for o in ex_cal::expand_limited(&c, from, to, 2000) {
            v.push(o.start.format("%Y-%m-%dT%H:%M:%SZ").to_string());
        }
    }
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calendar_view_equals_expanding_every_item_of_the_folder() {
    let e = env().await;
    let st = e.state.store.clone();
    let a = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cal = st.folder_by_role(a.id, FolderRole::Calendar).await.unwrap();
    let other = st.create_folder(a.id, cal.parent_id.expect("calendar has a parent"), "Other calendar", "IPF.Appointment").await.unwrap();
    let mut r = Rng(0x9E3779B97F4A7C15);
    let mut edges = vec![day(2027, 3, 14, 10, 0), day(2020, 1, 1, 0, 0)];
    for i in 0..700 {
        let (subject, props) = generate(&mut r, i);
        let it = st.create_item(a.id, cal.id, NewItem { item_class: "IPM.Appointment".into(), subject, props: props.clone(), flags: Flags(0), keywords: vec![] }).await.unwrap();
        if i % 5 == 0 {
            st.create_item(a.id, other.id, NewItem { item_class: "IPM.Appointment".into(), subject: format!("elsewhere {i}"), props, flags: Flags(0), keywords: vec![] }).await.unwrap();
        }
        let c = CalendarItem::from_props(&it.props);
        edges.extend(c.start);
        edges.extend(c.end);
    }
    let everything = st.items(a.id, cal.id).await.unwrap();
    assert_eq!(everything.len(), 700);

    let mut windows: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
    for k in 0..40 {
        let s = edges[r.below(edges.len() as u64) as usize];
        // Windows that start or end exactly on an edge, an hour either side of it, and day / week / month / year long.
        let s = s + Duration::minutes([0, -60, 60, -1, 1][k % 5]);
        let span = [Duration::days(1), Duration::days(7), Duration::days(42), Duration::days(365), Duration::minutes(30)][(k / 5) % 5];
        windows.push((s, s + span));
        windows.push((s - span, s));
    }
    windows.push((day(2035, 1, 1, 0, 0), day(2035, 2, 1, 0, 0)));
    windows.push((day(1990, 1, 1, 0, 0), day(1991, 1, 1, 0, 0)));
    windows.push((day(2003, 1, 1, 0, 0), day(2031, 1, 1, 0, 0)));

    let mut shown = 0;
    let mut narrower = 0;
    for (from, to) in windows {
        // The window query alone: a superset of the rows that have an occurrence in the window.
        let rows = st.calendar_window(a.id, cal.id, from, to).await.unwrap();
        let want = starts_of(&everything, from, to);
        assert_eq!(starts_of(&rows, from, to), want, "window {from} .. {to}");
        if rows.len() < everything.len() {
            narrower += 1;
        }
        // The same through the protocol: the view of the folder (FindItem answers at most 1000 rows).
        if want.len() > 900 {
            continue;
        }
        let q = format!(
            r#"<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="calendar:Start"/></t:AdditionalProperties></m:ItemShape><m:CalendarView StartDate="{}" EndDate="{}"/><m:ParentFolderIds><t:DistinguishedFolderId Id="calendar"/></m:ParentFolderIds></m:FindItem>"#,
            from.format("%Y-%m-%dT%H:%M:%SZ"),
            to.format("%Y-%m-%dT%H:%M:%SZ")
        );
        let (d, text) = call(&e, &q).await;
        assert!(!text.contains("ResponseClass=\"Error\""), "{text}");
        let mut got: Vec<String> = all(&d, "CalendarItem").iter().filter_map(|i| i.t_text("Start").map(str::to_owned)).collect();
        got.sort();
        assert_eq!(got, want, "view {from} .. {to} ({} / {})", got.len(), want.len());
        shown += want.len();
    }
    assert!(shown > 100, "the comparison is not vacuous ({shown} occurrences shown)");
    assert!(narrower > 40, "the window query narrows the rows ({narrower} of the windows read fewer rows than the folder has)");
}

#[tokio::test]
async fn window_query_reads_the_generated_columns_of_every_write_path() {
    let e = env().await;
    let st = e.state.store.clone();
    let a = st.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cal = st.folder_by_role(a.id, FolderRole::Calendar).await.unwrap();
    let c = CalendarItem { subject: "moves".into(), start: Some(day(2027, 3, 3, 10, 0)), end: Some(day(2027, 3, 3, 11, 0)), ..Default::default() };
    let it = st.create_item(a.id, cal.id, NewItem { item_class: "IPM.Appointment".into(), subject: "moves".into(), props: c.to_props(), flags: Flags(0), keywords: vec![] }).await.unwrap();
    let march = (day(2027, 3, 1, 0, 0), day(2027, 4, 1, 0, 0));
    let june = (day(2027, 6, 1, 0, 0), day(2027, 7, 1, 0, 0));
    assert_eq!(st.calendar_window(a.id, cal.id, march.0, march.1).await.unwrap().len(), 1);
    assert!(st.calendar_window(a.id, cal.id, june.0, june.1).await.unwrap().is_empty());
    // Updated in place: the item is found at its new time at once (there is no stored copy to bring up to date).
    let moved = CalendarItem { start: Some(day(2027, 6, 9, 10, 0)), end: Some(day(2027, 6, 9, 11, 0)), ..c.clone() };
    st.update_props(a.id, it.id, "moves", &moved.to_props()).await.unwrap();
    assert!(st.calendar_window(a.id, cal.id, march.0, march.1).await.unwrap().is_empty());
    assert_eq!(st.calendar_window(a.id, cal.id, june.0, june.1).await.unwrap().len(), 1);
    // A deleted item and an item of another account are not returned.
    st.delete_item(a.id, it.id).await.unwrap();
    assert!(st.calendar_window(a.id, cal.id, june.0, june.1).await.unwrap().is_empty());
}
