//! A calendar shaped like one migrated from Exchange 2016 (JSON props, no blob, odd items among thousands): the OWA calendar
//! calls must show every valid item, whatever the odd ones look like.

use super::*;
use ex_store::{Flags, FolderRole, NewItem};

fn appt(subject: Option<&str>, start: Option<&str>, end: Option<&str>, extra: Value) -> Value {
    let mut v = json!({"all_day": false, "busy": "busy", "dtstamp": "2026-01-01T00:00:00Z", "global_object_id": "040000008200E00074C5B7101A82E008",
        "is_cancelled": false, "is_meeting": false, "is_received": false, "meeting_request_sent": false, "response_requested": false,
        "sensitivity": "normal", "sequence": 0, "uid": "u", "start": start, "end": end, "organizer": {"name": "Alice", "email": "alice@example.test"},
        "my_response": "organizer", "timezone": "Pacific Standard Time", "reminder_minutes": null});
    if let Some(s) = subject {
        v["subject"] = json!(s);
    }
    for (k, x) in extra.as_object().cloned().unwrap_or_default() {
        if x == json!("<remove>") {
            v.as_object_mut().unwrap().remove(&k);
        } else {
            v[k] = x;
        }
    }
    v
}

async fn add(e: &Env, aid: i64, folder: i64, class: &str, props: Value) -> i64 {
    let subject = props["subject"].as_str().unwrap_or("").to_owned();
    e.state.store.create_item(aid, folder, NewItem { item_class: class.into(), subject, props, flags: Flags::SEEN, keywords: vec![] }).await.unwrap().id
}

async fn view(e: &Env, cookies: &str, canary: &str, folder_id: &str, start: &str, end: &str) -> (Resp, Value) {
    let r = service(e, cookies, canary, "GetCalendarView", &json!({"__type": "GetCalendarViewJsonRequest:#Exchange",
        "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013", "TimeZoneContext": {"__type": "TimeZoneContext:#Exchange", "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": "UTC"}}},
        "Body": {"__type": "GetCalendarViewRequest:#Exchange", "CalendarId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": folder_id}},
            "RangeStart": start, "RangeEnd": end}})).await;
    let v = r.json();
    (r, v)
}

#[allow(clippy::too_many_lines)]
async fn migrated_calendar(n_old: usize) {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cal = e.state.store.folder_by_role(acct.id, FolderRole::Calendar).await.unwrap();
    let events = e.state.store.create_folder(acct.id, cal.parent_id.unwrap_or(cal.id), "Events", "IPF.Appointment").await.unwrap();
    let stocks = e.state.store.create_folder(acct.id, cal.parent_id.unwrap_or(cal.id), "Stocks", "IPF.Appointment").await.unwrap();
    // Ordinary past items, then the interesting ones.
    for i in 0..n_old {
        let day = 1 + i % 28;
        let month = 1 + (i / 28) % 12;
        let year = 2003 + (i / 336) % 24;
        let s = format!("{year}-{month:02}-{day:02}T18:00:00Z");
        let en = format!("{year}-{month:02}-{day:02}T19:00:00Z");
        let mut x = json!({});
        if i % 5 == 0 {
            x["attendees"] = json!([{"name": "Bo", "email": "bo@example.test", "kind": "required", "response": "accepted"}, {"name": "", "email": "", "kind": "resource", "response": "not_responded"}]);
            x["is_meeting"] = json!(true);
        }
        if i % 58 == 0 {
            x["attachments"] = json!([{"name": "a.txt", "content_type": "text/plain", "inline": false, "size": 2, "data": "aGk="}]);
        }
        if i % 60 == 0 {
            x["categories"] = json!(["Blue category", "Red"]);
        }
        if i % 3 == 0 {
            x["body"] = json!({"kind": if i % 2 == 0 { "html" } else { "text" }, "text": "<p>hello</p>"});
            x["location"] = json!("Room 1");
        }
        if i % 60 == 1 {
            x["reminder_minutes"] = json!(15);
            x["allow_new_time_proposal"] = json!(false);
            x["sensitivity"] = json!("private");
            x["busy"] = json!("out_of_office");
            x["my_response"] = json!(null);
        }
        add(&e, acct.id, cal.id, "IPM.Appointment", appt(Some(&format!("old {i}")), Some(&s), Some(&en), x)).await;
    }
    let want = vec![
        appt(Some("plain"), Some("2026-12-08T18:00:00Z"), Some("2026-12-08T19:00:00Z"), json!({})),
        appt(None, Some("2026-12-08T20:00:00Z"), Some("2026-12-08T21:00:00Z"), json!({})),
        appt(Some("notz"), Some("2026-12-08T22:00:00Z"), Some("2026-12-08T23:00:00Z"), json!({"timezone": "<remove>"})),
        appt(Some("allday"), Some("2026-12-09T08:00:00Z"), Some("2026-12-10T08:00:00Z"), json!({"all_day": true, "timezone": "<remove>"})),
        appt(Some("nullstart"), None, None, json!({})),
        appt(Some("yearly31"), Some("2002-12-31T08:00:00Z"), Some("2003-01-01T08:00:00Z"), json!({"all_day": true, "timezone": "<remove>",
            "recurrence": {"interval": 1, "pattern": {"day": 31, "month": 12, "type": "yearly_by_date"}, "range": {"date": "2024-12-31T00:00:00Z", "type": "until"}}})),
        appt(Some("weekly"), Some("2025-01-06T18:00:00Z"), Some("2025-01-06T19:00:00Z"), json!({
            "recurrence": {"interval": 1, "pattern": {"days": ["monday"], "type": "weekly"}, "range": {"type": "no_end"}},
            "deleted_occurrences": ["2026-12-14T18:00:00Z"],
            "exceptions": [{"original_start": "2026-12-21T18:00:00Z", "start": "2026-12-21T20:00:00Z", "end": "2026-12-21T21:00:00Z", "subject": "moved"}]})),
    ];
    let soon = chrono::Utc::now() + chrono::Duration::hours(3);
    let soon = |h: i64| (soon + chrono::Duration::hours(h)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let want = [want, vec![appt(Some("reminder soon"), Some(&soon(0)), Some(&soon(1)), json!({"reminder_minutes": 15}))]].concat();
    for p in &want {
        add(&e, acct.id, cal.id, "IPM.Appointment", p.clone()).await;
    }
    add(&e, acct.id, events.id, "IPM.Appointment", appt(Some("ev"), Some("2026-12-08T10:00:00Z"), Some("2026-12-08T11:00:00Z"), json!({}))).await;
    add(&e, acct.id, stocks.id, "IPM.Appointment", appt(Some("st"), Some("2026-12-08T10:00:00Z"), Some("2026-12-08T11:00:00Z"), json!({}))).await;
    // The stray mail item in the calendar folder.
    add(&e, acct.id, cal.id, "IPM.Note", json!({})).await;

    let f = service(&e, &cookies, &canary, "GetCalendarFolders", &json!({})).await.json();
    let cals = f["CalendarGroups"][0]["Calendars"].as_array().unwrap();
    // Exchange provisions the read-only Birthdays calendar with the first Outlook on the web run
    // (`RequestDispatcher.FirstRunCalendarFeatures`).
    assert_eq!(cals.len(), 4, "{f}");
    let birthday = cals.iter().find(|c| c["CalendarFolderType"] == 3).unwrap();
    assert_eq!((birthday["CalendarName"].clone(), birthday["IsReadOnly"].clone(), birthday["IsRemovable"].clone()), (json!("Birthdays"), json!(true), json!(true)));
    let default = cals.iter().find(|c| c["IsDefaultCalendar"] == true).unwrap();
    let fid = default["CalendarFolderId"]["Id"].as_str().unwrap().to_owned();
    let t0 = std::time::Instant::now();
    let n = e.state.store.items(acct.id, cal.id).await.unwrap().len();
    eprintln!("store.items() of {n} items took {:?}", t0.elapsed());
    let t0 = std::time::Instant::now();
    let in_window = e
        .state
        .store
        .calendar_window(acct.id, cal.id, "2026-12-06T00:00:00Z".parse().unwrap(), "2026-12-27T00:00:00Z".parse().unwrap())
        .await
        .unwrap()
        .len();
    eprintln!("store.calendar_window() read {in_window} of {n} items in {:?}", t0.elapsed());
    assert!(n < 1000 || in_window < 50, "the window query reads only what can intersect the window ({in_window} of {n})");
    let t = std::time::Instant::now();
    let (r, v) = view(&e, &cookies, &canary, &fid, "2026-12-06T00:00:00.000", "2026-12-27T00:00:00.000").await;
    eprintln!("GetCalendarView took {:?}", t.elapsed());
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(v["Body"]["ResponseCode"], "NoError", "{}", r.body);
    let items = v["Body"]["Items"].as_array().unwrap_or_else(|| panic!("no Items: {}", r.body));
    let subjects: Vec<&str> = items.iter().map(|i| i["Subject"].as_str().unwrap_or("")).collect();
    eprintln!("{} items", items.len());
    for s in ["plain", "", "notz", "allday", "weekly", "moved"] {
        assert!(subjects.contains(&s), "{s} missing from {subjects:?}");
    }
    assert_eq!(subjects.iter().filter(|s| **s == "weekly").count(), 1, "{subjects:?}");
    assert!(items.iter().all(|i| i["ParentFolderId"]["Id"] == fid.as_str()), "ParentFolderId is the requested calendar");
    assert!(!subjects.contains(&"nullstart") && !subjects.contains(&"stray"));

    // The same items through the other readers.
    let hdr = json!({"RequestServerVersion": "Exchange2013"});
    // EWS FindItem with a CalendarView.
    let r = service(&e, &cookies, &canary, "FindItem", &json!({"Header": hdr, "Body": {"ItemShape": {"BaseShape": "Default"}, "Traversal": "Shallow",
        "CalendarView": {"StartDate": "2026-12-06T00:00:00Z", "EndDate": "2026-12-27T00:00:00Z"}, "ParentFolderIds": [{"__type": "FolderId:#Exchange", "Id": fid}]}})).await;
    let m = &r.json()["Body"]["ResponseMessages"]["Items"][0];
    assert_eq!(m["ResponseCode"], "NoError", "{}", r.body);
    let found = m["RootFolder"]["Items"].as_array().unwrap().len();
    assert_eq!(found, items.len(), "FindItem CalendarView and GetCalendarView list the same occurrences");
    // GetItem on one of them.
    let id = items.iter().find(|i| i["Subject"] == "plain").unwrap()["ItemId"]["Id"].clone();
    let r = service(&e, &cookies, &canary, "GetItem", &json!({"Header": hdr, "Body": {"ItemShape": {"BaseShape": "AllProperties"}, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": id}]}})).await;
    assert_eq!(r.json()["Body"]["ResponseMessages"]["Items"][0]["Items"][0]["Subject"], "plain", "{}", r.body);
    // GetReminders: the appointment 3 hours from now has its reminder.
    let r = service(&e, &cookies, &canary, "GetReminders", &json!({"Header": hdr, "Body": {"__type": "GetRemindersRequest:#Exchange",
        "EndTime": (chrono::Utc::now() + chrono::Duration::days(3)).format("%Y-%m-%dT%H:%M:%S").to_string(), "MaxItems": 0}})).await;
    let subjects: Vec<String> = r.json()["Body"]["Reminders"].as_array().unwrap().iter().map(|x| x["Subject"].as_str().unwrap_or("").to_owned()).collect();
    assert!(subjects.contains(&"reminder soon".to_owned()), "{}", r.body);
    // Free/busy: the plain appointment is a busy time.
    let r = service(&e, &cookies, &canary, "GetUserAvailabilityInternal", &json!({"request": {"__type": "GetUserAvailabilityInternalJsonRequest:#Exchange",
        "Header": {"__type": "JsonRequestHeaders:#Exchange", "RequestServerVersion": "Exchange2013", "TimeZoneContext": {"__type": "TimeZoneContext:#Exchange",
            "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": "UTC"}}},
        "Body": {"__type": "GetUserAvailabilityRequest:#Exchange",
            "MailboxDataArray": [{"__type": "MailboxData:#Exchange", "Email": {"__type": "EmailAddress:#Exchange", "Address": "alice@example.test"}}],
            "FreeBusyViewOptions": {"__type": "FreeBusyViewOptions:#Exchange", "MergedFreeBusyIntervalInMinutes": 30, "RequestedView": "DetailedMerged",
                "TimeWindow": {"__type": "Duration:#Exchange", "StartTime": "2026-12-06T00:00:00", "EndTime": "2026-12-27T00:00:00"}}}}})).await;
    let b = &r.json()["Body"];
    assert_eq!(b["Responses"][0]["ResponseMessage"]["ResponseCode"], "NoError", "{}", r.body);
    let busy: Vec<&str> = b["Responses"][0]["CalendarView"]["Items"].as_array().unwrap().iter().map(|i| i["Subject"].as_str().unwrap_or("")).collect();
    assert!(busy.contains(&"plain") && busy.contains(&"weekly"), "{busy:?}");
}

#[tokio::test]
async fn migrated_calendar_shows_in_the_view() {
    migrated_calendar(1_500).await;
}

/// 14,000 items, as the migrated mailbox has (slow: `cargo test -p ex-owa --release -- --ignored calendar_of_14000 --nocapture`).
#[tokio::test]
#[ignore]
async fn calendar_of_14000_items() {
    migrated_calendar(14_000).await;
}

/// The calendar calls must not need much stack: the server's worker threads were 2 MiB and a debug build overflowed on the
/// first `GetCalendarView` over appointments that have an organizer and attendees. Runs the whole flow (view, FindItem,
/// GetItem, GetReminders, free/busy) on a runtime whose only thread has a 1 MiB stack.
#[test]
fn calendar_calls_fit_in_a_small_stack() {
    let h = std::thread::Builder::new()
        .name("small-stack".into())
        .stack_size(1 << 20)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(migrated_calendar(60));
        })
        .unwrap();
    h.join().expect("the calendar calls overflowed or panicked on a 1 MiB stack");
}
