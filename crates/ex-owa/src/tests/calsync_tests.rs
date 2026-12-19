//! `SyncCalendar`, `ImportCalendarEvent` and `UpdateDelegateSharingPermission` (`calsync.rs`, `calimport.rs`,
//! `calsharing_ops.rs`) through real `service.svc` requests.

use super::*;
use base64::Engine as _;
use ex_store::{Flags, FolderRole, NewItem};

fn appt(subject: &str, start: &str, end: &str, extra: Value) -> Value {
    let mut v = json!({"all_day": false, "busy": "busy", "dtstamp": "2026-01-01T00:00:00Z", "is_cancelled": false, "is_meeting": false,
        "sensitivity": "normal", "sequence": 0, "uid": format!("uid-{subject}"), "start": start, "end": end, "subject": subject,
        "organizer": {"name": "Alice", "email": "alice@example.test"}, "my_response": "organizer", "timezone": "UTC"});
    for (k, x) in extra.as_object().cloned().unwrap_or_default() {
        v[k] = x;
    }
    v
}

struct Cal {
    e: Env,
    cookies: String,
    canary: String,
    acct: ex_store::Account,
    cal: ex_store::Folder,
    fid: String,
}

async fn cal() -> Cal {
    let e = env().await;
    let cookies = logon(&e, "alice@example.test", "secret", "4").await;
    let (cookies, canary) = get_canary(&e, &cookies).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let cal = e.state.store.folder_by_role(acct.id, FolderRole::Calendar).await.unwrap();
    let fid = ex_ews::EwsIds::new(&acct).folder(cal.id);
    Cal { e, cookies, canary, acct, cal, fid }
}

impl Cal {
    async fn add(&self, subject: &str, start: &str, end: &str, extra: Value) -> ex_store::Item {
        let props = appt(subject, start, end, extra);
        self.e.state.store.create_item(self.acct.id, self.cal.id, NewItem { item_class: "IPM.Appointment".into(), subject: subject.into(), props, flags: Flags::SEEN, keywords: vec![] }).await.unwrap()
    }
    fn id(&self, i: &ex_store::Item) -> String {
        ex_ews::EwsIds::new(&self.acct).item_of(i)
    }
    async fn sync(&self, state: &str, max: i64, extra: Value) -> Value {
        let mut q = json!({"SyncState": state, "FolderId": {"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": self.fid}},
            "WindowStart": "2026-12-01T00:00:00.000", "WindowEnd": "2026-12-31T00:00:00.000", "MaxChangesReturned": max, "RespondWithAdditionalData": false});
        for (k, x) in extra.as_object().cloned().unwrap_or_default() {
            q[k] = x;
        }
        let r = service(&self.e, &self.cookies, &self.canary, "SyncCalendar", &json!({"request": q})).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.json()
    }
}

fn ids_of(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|i| i["ItemId"]["Id"].as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn sync_calendar_first_sync_then_changes() {
    let c = cal().await;
    let a = c.add("A", "2026-12-08T18:00:00Z", "2026-12-08T19:00:00Z", json!({})).await;
    let far = c.add("Far", "2027-12-08T18:00:00Z", "2027-12-08T19:00:00Z", json!({})).await;
    let weekly = c
        .add("Weekly", "2026-11-02T18:00:00Z", "2026-11-02T19:00:00Z", json!({"recurrence": {"interval": 1, "pattern": {"days": ["monday"], "type": "weekly"}, "range": {"type": "no_end"}}}))
        .await;

    // The first sync answers the window through the view: the single item and the series (not the item out of the window).
    let first = c.sync("", 50, json!({})).await;
    assert_eq!(first["IncludesLastItemInRange"], true, "{first}");
    assert_eq!(ids_of(&first["UpdatedItems"]), vec![c.id(&a)], "{first}");
    assert_eq!(ids_of(&first["RecurrenceMastersWithInstances"]), vec![c.id(&weekly)], "{first}");
    assert_eq!(first["DeletedItems"], json!([]));
    assert_eq!(first["RecurrenceMastersWithoutInstances"], json!([]));
    assert_eq!(first["UnchangedRecurrenceMastersWithInstances"], json!([]));
    let upd = &first["UpdatedItems"][0];
    assert_eq!((upd["CalendarItemType"].clone(), upd["UID"].clone(), upd["Start"].clone()), (json!("Single"), json!("uid-A"), json!("2026-12-08T18:00:00Z")), "{first}");
    assert!(upd["ItemId"]["ChangeKey"].as_str().is_some_and(|k| !k.is_empty()));
    let state = first["SyncState"].as_str().unwrap();
    assert!(state.starts_with("v2,") && state.split(',').count() == 7, "{state}");

    // Nothing changed: nothing comes.
    let second = c.sync(state, 50, json!({})).await;
    for k in ["UpdatedItems", "DeletedItems", "RecurrenceMastersWithInstances", "RecurrenceMastersWithoutInstances"] {
        assert_eq!(second[k], json!([]), "{k}: {second}");
    }
    assert_eq!(second["IncludesLastItemInRange"], true);

    // A new item in the window, an item moved out of it, an item removed and the series changed: the change tracking answers them.
    let b = c.add("B", "2026-12-09T10:00:00Z", "2026-12-09T11:00:00Z", json!({})).await;
    let out = c.add("Out", "2026-12-10T10:00:00Z", "2026-12-10T11:00:00Z", json!({})).await;
    let gone = c.add("Gone", "2026-12-11T10:00:00Z", "2026-12-11T11:00:00Z", json!({})).await;
    let third = c.sync(second["SyncState"].as_str().unwrap(), 50, json!({})).await;
    let mut got = ids_of(&third["UpdatedItems"]);
    got.sort();
    let mut want = vec![c.id(&b), c.id(&out), c.id(&gone)];
    want.sort();
    assert_eq!(got, want, "{third}");
    // Without `RespondWithAdditionalData` the answer of the change tracking carries no UID and no times.
    let first_b = third["UpdatedItems"].as_array().unwrap().iter().find(|i| i["ItemId"]["Id"] == c.id(&b).as_str()).unwrap();
    assert_eq!((first_b["UID"].clone(), first_b["Start"].clone(), first_b["CalendarItemType"].clone()), (Value::Null, Value::Null, json!("Single")), "{third}");
    let with = c.sync(second["SyncState"].as_str().unwrap(), 50, json!({"RespondWithAdditionalData": true})).await;
    let wb = with["UpdatedItems"].as_array().unwrap().iter().find(|i| i["ItemId"]["Id"] == c.id(&b).as_str()).unwrap();
    assert_eq!((wb["UID"].clone(), wb["Start"].clone()), (json!("uid-B"), json!("2026-12-09T10:00:00Z")), "{with}");

    let st = third["SyncState"].as_str().unwrap();
    c.e.state.store.update_props(c.acct.id, out.id, "Out", &appt("Out", "2027-02-10T10:00:00Z", "2027-02-10T11:00:00Z", json!({}))).await.unwrap();
    c.e.state.store.delete_item(c.acct.id, gone.id).await.unwrap();
    let fourth = c.sync(st, 50, json!({})).await;
    let mut deleted = ids_of(&json!(fourth["DeletedItems"].as_array().unwrap().iter().map(|d| json!({"ItemId": d})).collect::<Vec<_>>()));
    deleted.sort();
    let mut want = vec![c.id(&out), c.id(&gone)];
    want.sort();
    assert_eq!(deleted, want, "the item moved out of the window and the removed one: {fourth}");
    assert_eq!(fourth["UpdatedItems"], json!([]), "{fourth}");
    // The series changed: it comes with its occurrences of the window (Occurrence items with their own ids).
    let st = fourth["SyncState"].as_str().unwrap();
    c.e.state.store.update_props(c.acct.id, weekly.id, "Weekly", &appt("Weekly", "2026-11-02T18:00:00Z", "2026-11-02T19:00:00Z", json!({"location": "Room 2",
        "recurrence": {"interval": 1, "pattern": {"days": ["monday"], "type": "weekly"}, "range": {"type": "no_end"}}}))).await.unwrap();
    let fifth = c.sync(st, 50, json!({})).await;
    assert_eq!(ids_of(&fifth["RecurrenceMastersWithInstances"]), vec![c.id(&weekly)], "{fifth}");
    let occ = fifth["UpdatedItems"].as_array().unwrap();
    assert!(occ.len() >= 4 && occ.iter().all(|o| o["CalendarItemType"] == "Occurrence" && o["UID"] == "uid-Weekly" && o["Start"].is_string()), "{fifth}");
    let _ = far;
}

#[tokio::test]
async fn sync_calendar_batches_and_resumes() {
    let c = cal().await;
    let mut want = Vec::new();
    for d in 1..=5 {
        let i = c.add(&format!("S{d}"), &format!("2026-12-{:02}T10:00:00Z", d + 1), &format!("2026-12-{:02}T11:00:00Z", d + 1), json!({})).await;
        want.push(c.id(&i));
    }
    let mut state = String::new();
    let mut got = Vec::new();
    for round in 0..10 {
        let v = c.sync(&state, 2, json!({})).await;
        got.extend(ids_of(&v["UpdatedItems"]));
        state = v["SyncState"].as_str().unwrap().to_owned();
        if v["IncludesLastItemInRange"] == true {
            break;
        }
        assert!(round < 9, "never finished");
        assert!(ids_of(&v["UpdatedItems"]).len() <= 2);
    }
    got.sort();
    want.sort();
    assert_eq!(got, want);
    // The finished state sees no more.
    let v = c.sync(&state, 2, json!({})).await;
    assert_eq!((v["UpdatedItems"].clone(), v["IncludesLastItemInRange"].clone()), (json!([]), json!(true)));
}

#[tokio::test]
async fn sync_calendar_validation() {
    let c = cal().await;
    let post = |body: Value| {
        let (e, k, n) = (&c.e, c.cookies.clone(), c.canary.clone());
        async move { service(e, &k, &n, "SyncCalendar", &body).await }
    };
    let fault = |r: &Resp| r.json()["Body"]["ExceptionName"].as_str().unwrap_or_default().to_owned();
    let folder = json!({"BaseFolderId": {"__type": "FolderId:#Exchange", "Id": c.fid}});
    let r = post(json!({})).await;
    assert_eq!((r.status, fault(&r)), (StatusCode::INTERNAL_SERVER_ERROR, "NullReferenceException".to_owned()), "{}", r.body);
    let r = post(json!({"request": {"FolderId": folder, "WindowEnd": "2026-12-31T00:00:00"}})).await;
    assert_eq!(fault(&r), "ArgumentNullException", "{}", r.body);
    let r = post(json!({"request": {"FolderId": folder, "WindowStart": "yesterday", "WindowEnd": "2026-12-31T00:00:00"}})).await;
    assert_eq!(fault(&r), "FormatException", "{}", r.body);
    let r = post(json!({"request": {"FolderId": folder, "WindowStart": "2026-12-31T00:00:00", "WindowEnd": "2026-12-01T00:00:00"}})).await;
    assert_eq!(fault(&r), "ArgumentException", "{}", r.body);
    assert!(r.body.contains("Window end time must be greater than start time"), "{}", r.body);
    let r = post(json!({"request": {"FolderId": folder, "WindowStart": "2026-12-01T00:00:00", "WindowEnd": "2226-12-31T00:00:00"}})).await;
    assert!(r.body.contains("Window time range is too large"), "{}", r.body);
    let r = post(json!({"request": {"FolderId": folder, "WindowStart": "2026-12-01T00:00:00", "WindowEnd": "2026-12-31T00:00:00", "MaxChangesReturned": -1}})).await;
    assert!(r.body.contains("maxChangesReturned < 0"), "{}", r.body);
    // A folder that is not a calendar, and a garbage state, which is read as the empty one.
    let inbox = c.e.state.store.folder_by_role(c.acct.id, FolderRole::Inbox).await.unwrap();
    let bad = json!({"BaseFolderId": {"__type": "FolderId:#Exchange", "Id": ex_ews::EwsIds::new(&c.acct).folder(inbox.id)}});
    let r = post(json!({"request": {"FolderId": bad, "WindowStart": "2026-12-01T00:00:00", "WindowEnd": "2026-12-31T00:00:00"}})).await;
    assert_eq!(fault(&r), "ObjectNotFoundException", "{}", r.body);
    let v = c.sync(&"x,".repeat(5000), 0, json!({})).await;
    assert_eq!(v["IncludesLastItemInRange"], true);
}

fn ics(events: &str) -> String {
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\n{events}END:VCALENDAR\r\n")
}

const TWO_EVENTS: &str = "BEGIN:VEVENT\r\nUID:imp-1\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20261208T100000Z\r\nDTEND:20261208T110000Z\r\nSUMMARY:Imported one\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:imp-2\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20261201T090000Z\r\nDTEND:20261201T093000Z\r\nRRULE:FREQ=WEEKLY;BYDAY=TU\r\nSUMMARY:Imported series\r\nEND:VEVENT\r\n";

#[tokio::test]
async fn import_calendar_event_file_and_errors() {
    let c = cal().await;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let target = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": c.fid}});
    let call = |body: Value| {
        let (e, k, n) = (&c.e, c.cookies.clone(), c.canary.clone());
        async move { service(e, &k, &n, "ImportCalendarEvent", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body})).await }
    };
    let code = |r: &Resp| (r.json()["Body"]["ResponseCode"].clone(), r.json()["Body"]["NumberOfEventsImported"].clone());

    let r = call(json!({"ImportedItemFolderId": target, "Content": b64(&ics(TWO_EVENTS))})).await;
    assert_eq!(code(&r), (json!("NoError"), json!(2)), "{}", r.body);
    let items = c.e.state.store.items(c.acct.id, c.cal.id).await.unwrap();
    let mut subjects: Vec<&str> = items.iter().map(|i| i.subject.as_str()).collect();
    subjects.sort_unstable();
    assert_eq!(subjects, vec!["Imported one", "Imported series"]);
    let series = items.iter().find(|i| i.subject == "Imported series").unwrap();
    assert!(series.props["recurrence"].is_object(), "{}", series.props);
    // The same file again: the events are found (unchanged), nothing is added.
    let r = call(json!({"ImportedItemFolderId": target, "Content": b64(&ics(TWO_EVENTS))})).await;
    assert_eq!(code(&r), (json!("NoError"), json!(2)), "{}", r.body);
    assert_eq!(c.e.state.store.items(c.acct.id, c.cal.id).await.unwrap().len(), 2);
    // A newer version of an event updates the item.
    let newer = TWO_EVENTS.replace("SUMMARY:Imported one", "SUMMARY:Imported one, changed").replace("DTSTAMP:20261201T000000Z\r\nDTSTART:20261208", "DTSTAMP:20261202T000000Z\r\nDTSTART:20261208");
    let r = call(json!({"ImportedItemFolderId": target, "Content": b64(&ics(&newer))})).await;
    assert_eq!(code(&r).0, "NoError", "{}", r.body);
    assert!(c.e.state.store.items(c.acct.id, c.cal.id).await.unwrap().iter().any(|i| i.subject == "Imported one, changed"));
    // An older one is refused: nothing imported.
    let older = "BEGIN:VEVENT\r\nUID:imp-1\r\nDTSTAMP:20250101T000000Z\r\nDTSTART:20261208T100000Z\r\nDTEND:20261208T110000Z\r\nSUMMARY:Old\r\nEND:VEVENT\r\n";
    let r = call(json!({"ImportedItemFolderId": target, "Content": b64(&ics(older))})).await;
    assert_eq!(code(&r).0, "ErrorInvalidOperation", "{}", r.body);

    // The errors, in the command's order.
    let r = call(json!({"ImportedItemFolderId": target})).await;
    assert_eq!(code(&r).0, "ErrorInvalidRequest", "neither content nor attachment: {}", r.body);
    let r = call(json!({"ImportedItemFolderId": target, "Content": ""})).await;
    assert_eq!(code(&r).0, "ErrorInvalidRequest", "{}", r.body);
    let r = call(json!({"Content": b64(&ics(TWO_EVENTS))})).await;
    assert_eq!(code(&r).0, "ErrorInvalidFolderId", "{}", r.body);
    let inbox = c.e.state.store.folder_by_role(c.acct.id, FolderRole::Inbox).await.unwrap();
    let inbox_id = json!({"BaseFolderId": {"__type": "FolderId:#Exchange", "Id": ex_ews::EwsIds::new(&c.acct).folder(inbox.id)}});
    let r = call(json!({"ImportedItemFolderId": inbox_id, "Content": b64(&ics(TWO_EVENTS))})).await;
    assert_eq!(code(&r).0, "ErrorCannotCreateCalendarItemInNonCalendarFolder", "{}", r.body);
    let r = call(json!({"ImportedItemFolderId": {"BaseFolderId": {"__type": "FolderId:#Exchange", "Id": "nonsense"}}, "Content": b64(&ics(TWO_EVENTS))})).await;
    assert_eq!(code(&r).0, "ErrorInvalidIdMalformed", "{}", r.body);
    let r = call(json!({"ImportedItemFolderId": target, "Content": b64("this is not a calendar")})).await;
    assert_eq!(code(&r).0, "ErrorInvalidOperation", "{}", r.body);
    let r = call(json!({"ImportedItemFolderId": target, "Content": "!!!not base64"})).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", r.body);
    // Over the limit: refused before the decode.
    let big = "A".repeat(15_000_000);
    let r = call(json!({"ImportedItemFolderId": target, "Content": big})).await;
    assert_eq!(code(&r).0, "ErrorInvalidRequest", "{}", &r.body[..r.body.len().min(300)]);
}

#[tokio::test]
async fn update_delegate_sharing_permission_sets_the_delivery_option() {
    let c = cal().await;
    let call = |body: Value| {
        let (e, k, n) = (&c.e, c.cookies.clone(), c.canary.clone());
        async move { service(e, &k, &n, "UpdateDelegateSharingPermission", &json!({"Header": {"RequestServerVersion": "Exchange2013"}, "Body": body})).await }
    };
    let cid = json!({"__type": "TargetFolderId:#Exchange", "BaseFolderId": {"__type": "FolderId:#Exchange", "Id": c.fid}});
    let code = |r: &Resp| r.json()["Body"]["ResponseCode"].clone();
    let get = || async {
        let req = crate::Req { state: c.e.state.clone(), method: axum::http::Method::GET, path: "/".into(), lpath: "/".into(), query: String::new(), headers: axum::http::HeaderMap::new(), host: "x".into(), scheme: "https" };
        crate::calshare_write::delegates(&req, &c.acct).await.delivery
    };
    let r = call(json!({"CalendarId": cid, "SelectedDeliveryOption": "DelegatesAndMe"})).await;
    assert_eq!((r.status, code(&r)), (StatusCode::OK, json!("NoError")), "{}", r.body);
    assert_eq!(get().await, 2);
    let r = call(json!({"CalendarId": cid, "SelectedDeliveryOption": "DelegatesOnly"})).await;
    assert_eq!(code(&r), "NoError", "{}", r.body);
    assert_eq!(get().await, 1);
    // `ValidateRequest`: no calendar id. The strict converter has no mapping for `None` and `NoForward`.
    let r = call(json!({"SelectedDeliveryOption": "DelegatesOnly"})).await;
    assert_eq!(code(&r), "ErrorInvalidRequest", "{}", r.body);
    for bad in [json!("None"), json!("NoForward"), json!(null), json!(0)] {
        let r = call(json!({"CalendarId": cid, "SelectedDeliveryOption": bad})).await;
        assert_eq!(code(&r), "ErrorInternalServerError", "{bad}: {}", r.body);
    }
    assert_eq!(get().await, 1, "a refused option changes nothing");
}
