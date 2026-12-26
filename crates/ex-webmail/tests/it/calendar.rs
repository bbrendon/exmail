//! The web mail client's calendar, contacts and people endpoints through its real request handler, with a temp-dir
//! store and local SMTP delivery (meeting requests and responses reach the other mailbox within the call).

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    response::Response,
};
use chrono::{Duration, Utc};
use ex_core::Config;
use ex_http::AppState;
use ex_store::{FolderRole, Store};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct Env {
    _dir: tempfile::TempDir,
    app: Router,
    store: Store,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let config = Config::from_toml(&format!("hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = {:?}\n[webmail]\nenabled = true\n", data)).unwrap();
    let store = Store::open(&data).await.unwrap();
    store.create_account("alice@example.com", "Alice Example", Some(&ex_auth::hash_password("alice-pw"))).await.unwrap();
    store.create_account("bob@example.com", "Bob Example", Some(&ex_auth::hash_password("bob-pw"))).await.unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    async fn h(State(s): State<AppState>, req: Request) -> Response {
        ex_webmail::handle(s, req).await
    }
    Env { _dir: dir, app: Router::new().fallback(h).with_state(state), store }
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A signed-in user: the cookie and the CSRF token.
struct User {
    cookie: String,
    csrf: String,
}

async fn raw(env: &Env, method: Method, uri: &str, headers: &[(&str, &str)], body: &str) -> Resp {
    let mut b = Request::builder().method(method).uri(uri).header("host", "mail.example.com");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = env.app.clone().oneshot(b.body(Body::from(body.to_owned())).unwrap()).await.unwrap();
    let (parts, body) = resp.into_parts();
    Resp { status: parts.status, headers: parts.headers, body: body.collect().await.unwrap().to_bytes().to_vec() }
}

async fn login(env: &Env, user: &str, pw: &str) -> User {
    let body = json!({ "username": user, "password": pw }).to_string();
    let r = raw(env, Method::POST, "/mail/api/v1/session", &[("content-type", "application/json")], &body).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let cookie = r.headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_owned();
    User { cookie, csrf: r.json()["csrfToken"].as_str().unwrap().to_owned() }
}

impl User {
    async fn call(&self, env: &Env, method: Method, path: &str, body: Option<Value>, extra: &[(&str, &str)]) -> Resp {
        let mut h: Vec<(&str, &str)> = vec![("cookie", &self.cookie), ("x-csrf-token", &self.csrf), ("content-type", "application/json")];
        h.extend_from_slice(extra);
        raw(env, method, &format!("/mail/api/v1{path}"), &h, &body.map(|b| b.to_string()).unwrap_or_default()).await
    }
    async fn get(&self, env: &Env, path: &str) -> Resp {
        self.call(env, Method::GET, path, None, &[]).await
    }
    async fn ok(&self, env: &Env, method: Method, path: &str, body: Option<Value>) -> Value {
        let r = self.call(env, method.clone(), path, body, &[]).await;
        assert!(r.status.is_success(), "{method} {path}: {} {}", r.status, r.text());
        if r.body.is_empty() { Value::Null } else { r.json() }
    }
}

fn day(days: i64) -> String {
    (Utc::now() + Duration::days(days)).format("%Y-%m-%d").to_string()
}

fn window(from: &str, to: &str) -> String {
    format!("startDateTime={from}T00:00:00Z&endDateTime={to}T00:00:00Z")
}

fn ids(v: &Value) -> Vec<String> {
    v["value"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_owned()).collect()
}

#[tokio::test]
async fn auth_csrf_and_bounds() {
    let env = env().await;
    for p in ["/mail/api/v1/me/calendars", "/mail/api/v1/me/contacts", "/mail/api/v1/me/people?$search=bob", "/mail/api/v1/me/events/1"] {
        assert_eq!(raw(&env, Method::GET, p, &[], "").await.status, StatusCode::UNAUTHORIZED, "{p}");
    }
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    // Writes need the CSRF token.
    let ev = json!({"subject": "x", "start": {"dateTime": "2027-01-04T09:00:00", "timeZone": "UTC"}, "end": {"dateTime": "2027-01-04T10:00:00", "timeZone": "UTC"}});
    for p in ["/mail/api/v1/me/events", "/mail/api/v1/me/contacts", "/mail/api/v1/me/calendar/getSchedule"] {
        let r = raw(&env, Method::POST, p, &[("cookie", &alice.cookie), ("content-type", "application/json")], &ev.to_string()).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{p}");
    }
    assert!(alice.get(&env, "/me/events").await.json()["value"].as_array().unwrap().is_empty());
    // The calendar view needs a window of at most 62 days.
    assert_eq!(alice.get(&env, "/me/calendarView").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.get(&env, &format!("/me/calendarView?{}", window("2027-01-01", "2027-03-05"))).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.get(&env, &format!("/me/calendarView?{}", window("2027-01-02", "2027-01-01"))).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.get(&env, "/me/calendarView?startDateTime=99999-01-01&endDateTime=99999-01-02").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.get(&env, &format!("/me/calendarView?{}", window("2027-01-01", "2027-03-03"))).await.status, StatusCode::OK);
    // Malformed input is refused, never a panic.
    for bad in [
        json!({"subject": "x"}),
        json!({"subject": 5, "start": ev["start"], "end": ev["end"]}),
        json!({"start": {"dateTime": "2027-01-04T09:00:00", "timeZone": "Mars/Olympus"}, "end": ev["end"]}),
        json!({"start": ev["end"], "end": ev["start"]}),
        json!({"start": {"dateTime": "0001-01-01T00:00:00"}, "end": ev["end"]}),
        json!({"start": ev["start"], "end": ev["end"], "isOnlineMeeting": true}),
        json!({"start": ev["start"], "end": ev["end"], "attendees": [{"emailAddress": {"address": "not an address"}}]}),
        json!({"start": ev["start"], "end": ev["end"], "recurrence": {"pattern": {"type": "weekly", "interval": 1}, "range": {"type": "noEnd"}}}),
        json!({"start": ev["start"], "end": ev["end"], "recurrence": {"pattern": {"type": "daily", "interval": 100000}, "range": {"type": "noEnd"}}}),
        json!({"start": ev["start"], "end": ev["end"], "recurrence": {"pattern": {"type": "daily"}, "range": {"type": "numbered", "numberOfOccurrences": 0}}}),
        json!({"start": ev["start"], "end": ev["end"], "isAllDay": true}),
        json!({"start": ev["start"], "end": ev["end"], "categories": vec!["a"; 51]}),
        json!({"start": ev["start"], "end": ev["end"], "reminderMinutesBeforeStart": -5}),
    ] {
        let r = alice.call(&env, Method::POST, "/me/events", Some(bad.clone()), &[]).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.text());
    }
    let r = alice.call(&env, Method::POST, "/me/events", Some(json!({"subject": "x".repeat(2 << 20)})), &[]).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    for id in ["0", "-1", "abc", "1.2.3", "99999999"] {
        assert_eq!(alice.get(&env, &format!("/me/events/{id}")).await.status, StatusCode::NOT_FOUND, "{id}");
    }
    assert_eq!(alice.call(&env, Method::PUT, "/me/events", None, &[]).await.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(alice.get(&env, "/me/calendars/nope").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn event_crud_time_zones_and_categories() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let cals = alice.get(&env, "/me/calendars").await.json();
    let default = &cals["value"][0];
    assert_eq!((default["isDefaultCalendar"].as_bool(), default["owner"]["address"].as_str()), (Some(true), Some("alice@example.com")));
    let cal_id = default["id"].as_str().unwrap().to_owned();
    assert_eq!(alice.get(&env, "/me/calendar").await.json()["id"], cal_id);

    let created = alice
        .ok(
            &env,
            Method::POST,
            "/me/events",
            Some(json!({
                "subject": "Planning",
                "body": {"contentType": "html", "content": "<p>Agenda<script>alert(1)</script></p>"},
                "start": {"dateTime": "2027-01-04T09:00:00", "timeZone": "Europe/Berlin"},
                "end": {"dateTime": "2027-01-04T10:30:00", "timeZone": "Europe/Berlin"},
                "location": {"displayName": "Room 1"},
                "showAs": "tentative",
                "sensitivity": "private",
                "categories": ["Red category"],
            })),
        )
        .await;
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["type"], "singleInstance");
    assert_eq!(created["start"], json!({"dateTime": "2027-01-04T08:00:00.0000000", "timeZone": "UTC"}));
    assert_eq!(created["originalStartTimeZone"], "W. Europe Standard Time");
    assert_eq!((created["isReminderOn"].as_bool(), created["reminderMinutesBeforeStart"].as_u64()), (Some(true), Some(15)));
    assert_eq!((created["showAs"].as_str(), created["sensitivity"].as_str(), created["isOrganizer"].as_bool()), (Some("tentative"), Some("private"), Some(true)));
    assert!(!created["body"]["content"].as_str().unwrap().contains("script"), "{}", created["body"]);
    assert_eq!(created["iCalUId"].as_str().unwrap().len(), 36);
    // Stored like EWS stores it: the typed item, categories also as keywords.
    let alice_id = env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id;
    let item = env.store.item(alice_id, id.parse().unwrap()).await.unwrap();
    assert_eq!((item.item_class.as_str(), item.subject.as_str(), item.keywords.clone()), ("IPM.Appointment", "Planning", vec!["Red category".to_owned()]));

    // Another zone on output, Windows or IANA name.
    for tz in ["Pacific Standard Time", "America/Los_Angeles"] {
        let r = alice.call(&env, Method::GET, &format!("/me/events/{id}"), None, &[("prefer", &format!("outlook.timezone=\"{tz}\""))]).await;
        assert_eq!(r.json()["start"], json!({"dateTime": "2027-01-04T00:00:00.0000000", "timeZone": tz}));
        assert_eq!(r.headers["preference-applied"].to_str().unwrap(), format!("outlook.timezone=\"{tz}\""));
    }

    let view = alice.get(&env, &format!("/me/calendarView?{}", window("2027-01-01", "2027-01-08"))).await.json();
    assert_eq!(ids(&view), vec![id.clone()]);
    assert!(ids(&alice.get(&env, &format!("/me/calendars/{cal_id}/calendarView?{}", window("2027-01-05", "2027-01-08"))).await.json()).is_empty());

    let patched = alice.ok(&env, Method::PATCH, &format!("/me/events/{id}"), Some(json!({"subject": "Planning 2", "isReminderOn": false, "categories": ["Blue"]}))).await;
    assert_eq!((patched["subject"].as_str(), patched["isReminderOn"].as_bool(), patched["location"]["displayName"].as_str()), (Some("Planning 2"), Some(false), Some("Room 1")));
    let item = env.store.item(alice_id, id.parse().unwrap()).await.unwrap();
    assert_eq!((item.subject.as_str(), item.keywords.clone()), ("Planning 2", vec!["Blue".to_owned()]));

    let r = alice.call(&env, Method::DELETE, &format!("/me/events/{id}"), None, &[]).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(alice.get(&env, &format!("/me/events/{id}")).await.status, StatusCode::NOT_FOUND);
    let deleted = env.store.folder_by_role(alice_id, FolderRole::DeletedItems).await.unwrap();
    assert_eq!(env.store.item(alice_id, id.parse().unwrap()).await.unwrap().folder_id, deleted.id);
}

#[tokio::test]
async fn recurrence_expands_across_dst_and_occurrences_can_be_edited() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    // Daily at 09:00 Berlin time; summer time starts on Sunday 2027-03-28.
    let series = alice
        .ok(
            &env,
            Method::POST,
            "/me/events",
            Some(json!({
                "subject": "Standup",
                "start": {"dateTime": "2027-03-25T09:00:00", "timeZone": "W. Europe Standard Time"},
                "end": {"dateTime": "2027-03-25T09:15:00", "timeZone": "W. Europe Standard Time"},
                "recurrence": {"pattern": {"type": "daily", "interval": 1}, "range": {"type": "numbered", "numberOfOccurrences": 6, "startDate": "2027-03-25"}},
            })),
        )
        .await;
    let sid = series["id"].as_str().unwrap().to_owned();
    assert_eq!(series["type"], "seriesMaster");
    assert_eq!(series["recurrence"]["pattern"]["type"], "daily");
    assert_eq!(series["recurrence"]["range"], json!({"type": "numbered", "startDate": "2027-03-25", "endDate": "0001-01-01", "recurrenceTimeZone": "W. Europe Standard Time", "numberOfOccurrences": 6}));
    let view = alice.get(&env, &format!("/me/calendarView?{}", window("2027-03-01", "2027-04-10"))).await.json();
    let starts: Vec<&str> = view["value"].as_array().unwrap().iter().map(|e| e["start"]["dateTime"].as_str().unwrap()).collect();
    assert_eq!(
        starts,
        vec!["2027-03-25T08:00:00.0000000", "2027-03-26T08:00:00.0000000", "2027-03-27T08:00:00.0000000", "2027-03-28T07:00:00.0000000", "2027-03-29T07:00:00.0000000", "2027-03-30T07:00:00.0000000"]
    );
    assert!(view["value"].as_array().unwrap().iter().all(|e| e["type"] == "occurrence" && e["seriesMasterId"] == sid.as_str() && e["recurrence"].is_null()));
    // In Berlin time every one is at nine.
    let r = alice.call(&env, Method::GET, &format!("/me/calendarView?{}", window("2027-03-01", "2027-04-10")), None, &[("prefer", "outlook.timezone=\"Europe/Berlin\"")]).await;
    assert!(r.json()["value"].as_array().unwrap().iter().all(|e| e["start"]["dateTime"].as_str().unwrap().ends_with("T09:00:00.0000000")), "{}", r.text());
    // Paging.
    let p = alice.get(&env, &format!("/me/calendarView?{}&$top=4", window("2027-03-01", "2027-04-10"))).await.json();
    assert_eq!(p["value"].as_array().unwrap().len(), 4);
    let next = p["@odata.nextLink"].as_str().unwrap().strip_prefix("/mail/api/v1").unwrap().to_owned();
    assert_eq!(alice.get(&env, &next).await.json()["value"].as_array().unwrap().len(), 2);

    // Move the Monday occurrence to 10:00 and drop the Tuesday one.
    let occs = ids(&alice.get(&env, &format!("/me/events/{sid}/instances?{}", window("2027-03-29", "2027-03-31"))).await.json());
    assert_eq!(occs.len(), 2);
    let moved = alice
        .ok(&env, Method::PATCH, &format!("/me/events/{}", occs[0]), Some(json!({"subject": "Standup (late)", "start": {"dateTime": "2027-03-29T10:00:00", "timeZone": "Europe/Berlin"}, "end": {"dateTime": "2027-03-29T10:15:00", "timeZone": "Europe/Berlin"}})))
        .await;
    assert_eq!((moved["type"].as_str(), moved["subject"].as_str(), moved["start"]["dateTime"].as_str()), (Some("exception"), Some("Standup (late)"), Some("2027-03-29T08:00:00.0000000")));
    assert_eq!(alice.call(&env, Method::PATCH, &format!("/me/events/{}", occs[0]), Some(json!({"recurrence": null})), &[]).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.call(&env, Method::DELETE, &format!("/me/events/{}", occs[1]), None, &[]).await.status, StatusCode::NO_CONTENT);
    let view = alice.get(&env, &format!("/me/calendarView?{}", window("2027-03-01", "2027-04-10"))).await.json();
    let rows: Vec<(String, String)> = view["value"].as_array().unwrap().iter().map(|e| (e["type"].as_str().unwrap().to_owned(), e["subject"].as_str().unwrap().to_owned())).collect();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[4], ("exception".to_owned(), "Standup (late)".to_owned()));
    assert_eq!(alice.get(&env, &format!("/me/events/{}", occs[1])).await.status, StatusCode::NOT_FOUND);
    // A time that is no occurrence of the series is no event.
    assert_eq!(alice.get(&env, &format!("/me/events/{sid}.1")).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn all_day_events_keep_their_dates_in_every_zone() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let e = alice
        .ok(
            &env,
            Method::POST,
            "/me/events",
            Some(json!({"subject": "Holiday", "isAllDay": true, "start": {"dateTime": "2027-12-24T00:00:00", "timeZone": "Pacific Standard Time"}, "end": {"dateTime": "2027-12-26T00:00:00", "timeZone": "Pacific Standard Time"}, "showAs": "oof"})),
        )
        .await;
    assert_eq!(e["isAllDay"], true);
    for tz in ["Tokyo Standard Time", "UTC", "America/Los_Angeles"] {
        let r = alice.call(&env, Method::GET, &format!("/me/events/{}", e["id"].as_str().unwrap()), None, &[("prefer", &format!("outlook.timezone=\"{tz}\""))]).await.json();
        assert_eq!((r["start"]["dateTime"].as_str(), r["end"]["dateTime"].as_str()), (Some("2027-12-24T00:00:00.0000000"), Some("2027-12-26T00:00:00.0000000")), "{tz}");
    }
    let view = alice.get(&env, &format!("/me/calendarView?{}", window("2027-12-25", "2027-12-26"))).await.json();
    assert_eq!(view["value"].as_array().unwrap().len(), 1);
    // Not at midnight: refused.
    let r = alice.call(&env, Method::POST, "/me/events", Some(json!({"isAllDay": true, "start": {"dateTime": "2027-12-24T10:00:00", "timeZone": "UTC"}, "end": {"dateTime": "2027-12-25T10:00:00", "timeZone": "UTC"}})), &[]).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn meeting_request_response_and_cancellation_go_through_the_assistants() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let (a_id, b_id) = (env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id, env.store.account_by_address("bob@example.com").await.unwrap().unwrap().id);
    let d = day(5);
    let m = alice
        .ok(
            &env,
            Method::POST,
            "/me/events",
            Some(json!({
                "subject": "Review",
                "body": {"contentType": "text", "content": "Please come."},
                "start": {"dateTime": format!("{d}T10:00:00"), "timeZone": "UTC"},
                "end": {"dateTime": format!("{d}T11:00:00"), "timeZone": "UTC"},
                "attendees": [{"type": "required", "emailAddress": {"name": "Bob", "address": "bob@example.com"}}],
            })),
        )
        .await;
    let mid = m["id"].as_str().unwrap().to_owned();
    assert_eq!((m["isOrganizer"].as_bool(), m["isDraft"].as_bool(), m["responseStatus"]["response"].as_str()), (Some(true), Some(false), Some("organizer")));
    assert_eq!(m["attendees"][0]["status"]["response"], "notResponded");
    // Bob: the request in his Inbox, the meeting in his calendar (as the Calendar Attendant puts it there).
    let inbox = env.store.folder_by_role(b_id, FolderRole::Inbox).await.unwrap();
    let requests = env.store.items(b_id, inbox.id).await.unwrap();
    assert_eq!(requests.iter().map(|i| i.item_class.as_str()).collect::<Vec<_>>(), vec!["IPM.Schedule.Meeting.Request"]);
    let sent = env.store.folder_by_role(a_id, FolderRole::SentItems).await.unwrap();
    assert_eq!(env.store.items(a_id, sent.id).await.unwrap().len(), 1);
    let w = format!("startDateTime={d}T00:00:00Z&endDateTime={d}T23:59:00Z");
    let view = bob.get(&env, &format!("/me/calendarView?{w}")).await.json();
    let theirs = &view["value"][0];
    assert_eq!((theirs["subject"].as_str(), theirs["isOrganizer"].as_bool(), theirs["responseStatus"]["response"].as_str()), (Some("Review"), Some(false), Some("notResponded")));
    assert_eq!(theirs["organizer"]["emailAddress"]["address"], "alice@example.com");
    let bid = theirs["id"].as_str().unwrap().to_owned();
    // The organizer cannot answer her own meeting; the attendee cannot cancel it.
    assert_eq!(alice.call(&env, Method::POST, &format!("/me/events/{mid}/accept"), Some(json!({})), &[]).await.status, StatusCode::BAD_REQUEST);
    let r = bob.call(&env, Method::POST, &format!("/me/events/{bid}/cancel"), Some(json!({})), &[]).await;
    assert_eq!((r.status, r.json()["error"]["code"].as_str()), (StatusCode::BAD_REQUEST, Some("ErrorCalendarIsNotOrganizer")));

    // Bob accepts with a comment: Alice's meeting shows his answer.
    let r = bob.call(&env, Method::POST, &format!("/me/events/{bid}/accept"), Some(json!({"comment": "See you", "sendResponse": true})), &[]).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let mine = alice.get(&env, &format!("/me/events/{mid}")).await.json();
    assert_eq!(mine["attendees"][0]["status"]["response"], "accepted", "{mine}");
    assert_eq!(bob.get(&env, &format!("/me/events/{bid}")).await.json()["responseStatus"]["response"], "accepted");
    // Alice has Bob's response in her Inbox (it updated her meeting at delivery).
    let a_inbox = env.store.folder_by_role(a_id, FolderRole::Inbox).await.unwrap();
    assert!(env.store.items(a_id, a_inbox.id).await.unwrap().iter().any(|i| i.item_class == "IPM.Schedule.Meeting.Resp.Pos"));

    // Alice moves the meeting: Bob gets the update.
    alice.ok(&env, Method::PATCH, &format!("/me/events/{mid}"), Some(json!({"start": {"dateTime": format!("{d}T12:00:00"), "timeZone": "UTC"}, "end": {"dateTime": format!("{d}T13:00:00"), "timeZone": "UTC"}}))).await;
    let theirs = bob.get(&env, &format!("/me/calendarView?{w}")).await.json();
    assert_eq!(theirs["value"][0]["start"]["dateTime"], format!("{d}T12:00:00.0000000"));
    // A change only Alice sees (her reminder) sends nothing.
    let before = env.store.items(b_id, inbox.id).await.unwrap().len();
    alice.ok(&env, Method::PATCH, &format!("/me/events/{mid}"), Some(json!({"reminderMinutesBeforeStart": 30}))).await;
    assert_eq!(env.store.items(b_id, inbox.id).await.unwrap().len(), before);

    // Alice cancels: Bob's copy is cancelled, hers goes to Deleted Items.
    let r = alice.call(&env, Method::POST, &format!("/me/events/{mid}/cancel"), Some(json!({"comment": "Sorry"})), &[]).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(alice.get(&env, &format!("/me/events/{mid}")).await.status, StatusCode::NOT_FOUND);
    let theirs = bob.get(&env, &format!("/me/calendarView?{w}")).await.json();
    assert_eq!(theirs["value"][0]["isCancelled"], true, "{theirs}");
    assert!(env.store.items(b_id, inbox.id).await.unwrap().iter().any(|i| i.item_class == "IPM.Schedule.Meeting.Canceled"));
}

#[tokio::test]
async fn decline_without_response_and_cross_account_denial() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let d = day(6);
    let m = alice
        .ok(
            &env,
            Method::POST,
            "/me/events",
            Some(json!({"subject": "Sync", "start": {"dateTime": format!("{d}T08:00:00"), "timeZone": "UTC"}, "end": {"dateTime": format!("{d}T09:00:00"), "timeZone": "UTC"}, "attendees": [{"emailAddress": {"address": "bob@example.com"}}]})),
        )
        .await;
    let mid = m["id"].as_str().unwrap().to_owned();
    // Bob cannot reach Alice's event by its id, nor change, answer or delete it.
    assert_eq!(bob.get(&env, &format!("/me/events/{mid}")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(bob.call(&env, Method::PATCH, &format!("/me/events/{mid}"), Some(json!({"subject": "mine"})), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(bob.call(&env, Method::POST, &format!("/me/events/{mid}/decline"), Some(json!({})), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(bob.call(&env, Method::DELETE, &format!("/me/events/{mid}"), None, &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(alice.get(&env, &format!("/me/events/{mid}")).await.json()["subject"], "Sync");
    // Bob declines without a response: his copy goes, Alice hears nothing.
    let w = format!("startDateTime={d}T00:00:00Z&endDateTime={d}T23:59:00Z");
    let bid = ids(&bob.get(&env, &format!("/me/calendarView?{w}")).await.json()).remove(0);
    let r = bob.call(&env, Method::POST, &format!("/me/events/{bid}/decline"), Some(json!({"sendResponse": false})), &[]).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert!(ids(&bob.get(&env, &format!("/me/calendarView?{w}")).await.json()).is_empty());
    assert_eq!(alice.get(&env, &format!("/me/events/{mid}")).await.json()["attendees"][0]["status"]["response"], "notResponded");
}

#[tokio::test]
async fn get_schedule_follows_free_busy_rights() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let d = day(3);
    for (who, subject, private) in [(&bob, "Dentist", false), (&bob, "Secret", true), (&alice, "Mine", false)] {
        let sens = if private { "private" } else { "normal" };
        let hour = if private { 14 } else { 9 };
        who.ok(
            &env,
            Method::POST,
            "/me/events",
            Some(json!({"subject": subject, "sensitivity": sens, "start": {"dateTime": format!("{d}T{hour:02}:00:00"), "timeZone": "UTC"}, "end": {"dateTime": format!("{d}T{:02}:00:00", hour + 1), "timeZone": "UTC"}})),
        )
        .await;
    }
    let req = json!({"schedules": ["bob@example.com", "alice@example.com", "nobody@example.com"], "startTime": {"dateTime": format!("{d}T08:00:00"), "timeZone": "UTC"}, "endTime": {"dateTime": format!("{d}T16:00:00"), "timeZone": "UTC"}, "availabilityViewInterval": 60});
    let r = alice.ok(&env, Method::POST, "/me/calendar/getSchedule", Some(req.clone())).await;
    let v = r["value"].as_array().unwrap();
    // Bob's calendar by default: busy times only.
    assert_eq!(v[0]["availabilityView"], "02000020");
    assert_eq!(v[0]["scheduleItems"].as_array().unwrap().len(), 2);
    assert!(v[0]["scheduleItems"].as_array().unwrap().iter().all(|i| i.get("subject").is_none() && i["status"] == "busy"));
    // Her own: everything.
    assert_eq!(v[1]["scheduleItems"][0]["subject"], "Mine");
    assert_eq!(v[2]["error"]["responseCode"], "ErrorMailRecipientNotFound");
    let mut long = req.clone();
    long["endTime"]["dateTime"] = json!((Utc::now() + Duration::days(80)).format("%Y-%m-%dT00:00:00").to_string());
    assert_eq!(alice.call(&env, Method::POST, "/me/calendar/getSchedule", Some(long), &[]).await.status, StatusCode::BAD_REQUEST);
    let mut odd = req;
    odd["availabilityViewInterval"] = json!(2);
    assert_eq!(alice.call(&env, Method::POST, "/me/calendar/getSchedule", Some(odd), &[]).await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn get_schedule_carries_the_working_hours_of_each_mailbox() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = env.store.account_by_address("bob@example.com").await.unwrap().unwrap();
    let w = ex_store::WorkingHours { days: 127, start_minutes: 600, end_minutes: 930, time_zone: ex_owa::shared_options::work_hours_zone("W. Europe Standard Time"), is_default: false };
    env.store.set_working_hours(bob.id, &w).await.unwrap();
    let d = day(3);
    let req = json!({"schedules": ["bob@example.com", "alice@example.com"], "startTime": {"dateTime": format!("{d}T08:00:00"), "timeZone": "UTC"}, "endTime": {"dateTime": format!("{d}T16:00:00"), "timeZone": "UTC"}});
    let v = alice.ok(&env, Method::POST, "/me/calendar/getSchedule", Some(req)).await;
    let v = v["value"].as_array().unwrap();
    assert_eq!(v[0]["workingHours"], json!({"daysOfWeek": ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"], "startTime": "10:00:00.0000000", "endTime": "15:30:00.0000000", "timeZone": {"name": "W. Europe Standard Time"}}));
    // The working period inside the window, in the answer's zone (UTC): 10:00 to 15:30 in Berlin is 9:00 or 8:00 UTC onward.
    let seg = v[0]["workSegments"].as_array().unwrap();
    assert_eq!(seg.len(), 1, "{seg:?}");
    let t = |x: &Value| chrono::NaiveDateTime::parse_from_str(&x.as_str().unwrap()[..19], "%Y-%m-%dT%H:%M:%S").unwrap();
    assert_eq!(t(&seg[0]["end"]["dateTime"]) - t(&seg[0]["start"]["dateTime"]), Duration::minutes(330));
    assert!(["08:00", "09:00"].contains(&&seg[0]["start"]["dateTime"].as_str().unwrap()[11..16]));
    // No working hours message: Monday to Friday, 8:00 to 17:00.
    assert_eq!(v[1]["workingHours"]["daysOfWeek"].as_array().unwrap().len(), 5);
    assert_eq!(v[1]["workingHours"]["startTime"], "08:00:00.0000000");
    assert_eq!(v[1]["workingHours"]["endTime"], "17:00:00.0000000");
}

#[tokio::test]
async fn find_meeting_times_suggests_slots_where_everybody_is_free() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    // Next Monday at least three days ahead, so working time is certain and nothing lies in the past.
    let mut date = (Utc::now() + Duration::days(3)).date_naive();
    while chrono::Datelike::weekday(&date) != chrono::Weekday::Mon {
        date += Duration::days(1);
    }
    let d = date.format("%Y-%m-%d").to_string();
    let next = (date + Duration::days(1)).format("%Y-%m-%d").to_string();
    // Bob is busy 9:00 to 12:00; both work 8:00 to 17:00 UTC (the default hours of a mailbox without any).
    bob.ok(&env, Method::POST, "/me/events", Some(json!({"subject": "Busy", "start": {"dateTime": format!("{d}T09:00:00"), "timeZone": "UTC"}, "end": {"dateTime": format!("{d}T12:00:00"), "timeZone": "UTC"}}))).await;
    let req = json!({
        "attendees": [{"type": "required", "emailAddress": {"address": "bob@example.com", "name": "Bob"}}],
        "timeConstraint": {"activityDomain": "work", "timeslots": [{"start": {"dateTime": format!("{d}T00:00:00"), "timeZone": "UTC"}, "end": {"dateTime": format!("{next}T00:00:00"), "timeZone": "UTC"}}]},
        "meetingDuration": "PT1H", "maxCandidates": 50, "returnSuggestionReasons": true,
    });
    let r = alice.ok(&env, Method::POST, "/me/findMeetingTimes", Some(req.clone())).await;
    let all = r["meetingTimeSuggestions"].as_array().unwrap();
    assert!(!all.is_empty(), "{r}");
    let starts: Vec<String> = all.iter().map(|s| s["meetingTimeSlot"]["start"]["dateTime"].as_str().unwrap()[11..16].to_owned()).collect();
    // The busy hours never appear, working hours only (8:00 to 17:00 UTC), best first.
    for s in &starts {
        assert!(!("09:00".."11:30").contains(&s.as_str()), "{starts:?}");
        assert!(s.as_str() >= "08:00" && s.as_str() <= "16:00", "{starts:?}");
    }
    assert!(starts.contains(&"12:00".to_owned()) && starts.contains(&"08:00".to_owned()));
    // Half-covered times (8:30, 11:30) stay as Good (weighted conflict 25 %) but rate after every free time.
    let pos = |h: &str| starts.iter().position(|s| s == h).unwrap();
    assert!(pos("08:30") > pos("16:00") && pos("11:30") > pos("16:00"), "{starts:?}");
    assert_eq!(all[pos("08:30")]["attendeeAvailability"][0]["availability"], "busy");
    let first = &all[0];
    assert_eq!(first["organizerAvailability"], "free");
    assert_eq!(first["attendeeAvailability"][0]["attendee"]["emailAddress"]["address"], "bob@example.com");
    assert_eq!(first["attendeeAvailability"][0]["availability"], "free");
    assert_eq!(first["meetingTimeSlot"]["end"]["timeZone"], "UTC");
    assert!(first["suggestionReason"].is_string());
    // Candidates are capped.
    let mut few = req.clone();
    few["maxCandidates"] = json!(2);
    assert_eq!(alice.ok(&env, Method::POST, "/me/findMeetingTimes", Some(few)).await["meetingTimeSuggestions"].as_array().unwrap().len(), 2);
    // Validation: SuggestionsViewOptions (duration 30..1440), a malformed duration, no slots.
    for (k, v) in [("meetingDuration", json!("PT10M")), ("meetingDuration", json!("one hour")), ("maxCandidates", json!(0)), ("timeConstraint", json!({"timeslots": []}))] {
        let mut bad = req.clone();
        bad[k] = v;
        assert_eq!(alice.call(&env, Method::POST, "/me/findMeetingTimes", Some(bad), &[]).await.status, StatusCode::BAD_REQUEST, "{k}");
    }
    assert_eq!(alice.call(&env, Method::GET, "/me/findMeetingTimes", None, &[]).await.status, StatusCode::METHOD_NOT_ALLOWED);
    // Without a session: refused like every other route.
    assert_eq!(raw(&env, Method::POST, "/mail/api/v1/me/findMeetingTimes", &[("content-type", "application/json")], &req.to_string()).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn contacts_crud_folders_and_people_search() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let folders = alice.get(&env, "/me/contactFolders").await.json();
    assert_eq!(folders["value"][0]["wellKnownName"], "contacts");
    let c = alice
        .ok(
            &env,
            Method::POST,
            "/me/contacts",
            Some(json!({
                "givenName": "Carol", "surname": "Jones", "companyName": "Contoso", "jobTitle": "Engineer",
                "emailAddresses": [{"name": "Carol", "address": "carol@contoso.test"}],
                "businessPhones": ["+1 555 0100"], "mobilePhone": "+1 555 0101",
                "homeAddress": {"street": "1 Main St", "city": "Springfield", "postalCode": "12345", "countryOrRegion": "US"},
                "birthday": "1990-05-17", "personalNotes": "Met at the conference.", "categories": ["Friends"],
            })),
        )
        .await;
    let cid = c["id"].as_str().unwrap().to_owned();
    assert_eq!((c["displayName"].as_str(), c["mobilePhone"].as_str(), c["homeAddress"]["city"].as_str()), (Some("Carol Jones"), Some("+1 555 0101"), Some("Springfield")));
    assert_eq!(c["birthday"], "1990-05-17T00:00:00Z");
    // Stored as EWS stores a contact.
    let a_id = env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id;
    let item = env.store.item(a_id, cid.parse().unwrap()).await.unwrap();
    assert_eq!((item.item_class.as_str(), item.subject.as_str()), ("IPM.Contact", "Carol Jones"));
    assert_eq!(item.props["emails"]["EmailAddress1"], "carol@contoso.test");
    assert_eq!(item.props["phones"]["BusinessPhone"], "+1 555 0100");

    let p = alice.ok(&env, Method::PATCH, &format!("/me/contacts/{cid}"), Some(json!({"jobTitle": "Lead", "businessPhones": [], "homeAddress": null}))).await;
    assert_eq!((p["jobTitle"].as_str(), p["businessPhones"].as_array().unwrap().len(), p["homeAddress"]["city"].as_str(), p["companyName"].as_str()), (Some("Lead"), 0, Some(""), Some("Contoso")));
    let list = alice.get(&env, "/me/contacts").await.json();
    assert_eq!((list["@odata.count"].as_u64(), ids(&list)), (Some(1), vec![cid.clone()]));
    for bad in [json!({}), json!({"emailAddresses": [{"address": "x"}]}), json!({"givenName": 5}), json!({"birthday": "tomorrow"}), json!({"emailAddresses": [{"address": "a@b.c"}, {"address": "a@b.c"}, {"address": "a@b.c"}, {"address": "a@b.c"}]})] {
        assert_eq!(alice.call(&env, Method::POST, "/me/contacts", Some(bad.clone()), &[]).await.status, StatusCode::BAD_REQUEST, "{bad}");
    }

    // People: contacts first, then the directory.
    let people = alice.get(&env, "/me/people?$search=%22carol%22").await.json();
    assert_eq!(people["value"][0]["personType"]["subclass"], "PersonalContact");
    assert_eq!(people["value"][0]["scoredEmailAddresses"][0]["address"], "carol@contoso.test");
    let people = alice.get(&env, "/me/people?$search=bob").await.json();
    assert_eq!(people["value"].as_array().unwrap().len(), 1);
    assert_eq!((people["value"][0]["displayName"].as_str(), people["value"][0]["personType"]["subclass"].as_str()), (Some("Bob Example"), Some("OrganizationUser")));
    assert_eq!(alice.get(&env, "/me/people?$top=1").await.json()["value"].as_array().unwrap().len(), 1);
    assert_eq!(alice.get(&env, &format!("/me/people?$search={}", "x".repeat(300))).await.status, StatusCode::BAD_REQUEST);

    // Bob cannot see or change Alice's contact, and his people search does not find it.
    assert_eq!(bob.get(&env, &format!("/me/contacts/{cid}")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(bob.call(&env, Method::PATCH, &format!("/me/contacts/{cid}"), Some(json!({"jobTitle": "x"})), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(bob.call(&env, Method::DELETE, &format!("/me/contacts/{cid}"), None, &[]).await.status, StatusCode::NOT_FOUND);
    assert!(bob.get(&env, "/me/people?$search=carol").await.json()["value"].as_array().unwrap().is_empty());

    assert_eq!(alice.call(&env, Method::DELETE, &format!("/me/contacts/{cid}"), None, &[]).await.status, StatusCode::NO_CONTENT);
    assert_eq!(alice.get(&env, &format!("/me/contacts/{cid}")).await.status, StatusCode::NOT_FOUND);
}

async fn next(body: &mut Body) -> Option<String> {
    match tokio::time::timeout(std::time::Duration::from_secs(5), body.frame()).await {
        Ok(Some(Ok(f))) => f.into_data().ok().map(|d| String::from_utf8_lossy(&d).into_owned()),
        _ => None,
    }
}

#[tokio::test]
async fn events_stream_names_calendar_changes() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let a_id = env.store.account_by_address("alice@example.com").await.unwrap().unwrap().id;
    let cal = env.store.folder_by_role(a_id, FolderRole::Calendar).await.unwrap();
    let req = Request::builder().method(Method::GET).uri("/mail/api/v1/events").header("host", "mail.example.com").header("cookie", &alice.cookie).body(Body::empty()).unwrap();
    let mut body = env.app.clone().oneshot(req).await.unwrap().into_body();
    assert!(next(&mut body).await.unwrap().contains("event: ready"));
    alice.ok(&env, Method::POST, "/me/events", Some(json!({"subject": "x", "start": {"dateTime": "2027-01-04T09:00:00"}, "end": {"dateTime": "2027-01-04T10:00:00"}}))).await;
    let ev = next(&mut body).await.unwrap();
    assert_eq!(ev, format!("event: change\ndata: {{\"folderIds\":[\"{}\"],\"types\":[\"calendar\"]}}\n\n", cal.id));
}

#[tokio::test]
async fn event_search_finds_occurrences_by_subject_and_location_in_a_bounded_window() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let ev = |subject: &str, location: &str, date: &str| {
        json!({
            "subject": subject,
            "location": {"displayName": location},
            "start": {"dateTime": format!("{date}T10:00:00"), "timeZone": "UTC"},
            "end": {"dateTime": format!("{date}T11:00:00"), "timeZone": "UTC"},
        })
    };
    alice.ok(&env, Method::POST, "/me/events", Some(ev("Budget Review", "Room 1", "2027-02-01"))).await;
    alice.ok(&env, Method::POST, "/me/events", Some(ev("Lunch", "Budget corner", "2027-05-01"))).await;
    alice.ok(&env, Method::POST, "/me/events", Some(ev("Budget review", "Room 2", "2028-06-01"))).await;
    let mut weekly = ev("Team budget sync", "", "2027-03-01");
    weekly["recurrence"] = json!({"pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday"]}, "range": {"type": "numbered", "numberOfOccurrences": 3, "startDate": "2027-03-01"}});
    alice.ok(&env, Method::POST, "/me/events", Some(weekly)).await;

    let q = |search: &str, from: &str, to: &str| format!("/me/events?$search={}&{}", search, window(from, to));
    let subjects = |v: &Value| v["value"].as_array().unwrap().iter().map(|e| e["subject"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    // Every word, any case, subject or location, occurrences expanded, in start order; the 2028 one is outside.
    let r = alice.get(&env, &q("%22BUDGET%22", "2027-01-01", "2027-12-31")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(subjects(&r.json()), ["Budget Review", "Team budget sync", "Team budget sync", "Team budget sync", "Lunch"]);
    assert!(r.json()["value"][1]["type"] == "occurrence");
    assert_eq!(subjects(&alice.get(&env, &q("budget%20room", "2027-01-01", "2027-12-31")).await.json()), ["Budget Review"]);
    assert!(subjects(&alice.get(&env, &q("nothing", "2027-01-01", "2027-12-31")).await.json()).is_empty());
    // Paging keeps the search.
    let p = alice.get(&env, &format!("{}&$top=2", q("budget", "2027-01-01", "2027-12-31"))).await.json();
    let next = p["@odata.nextLink"].as_str().unwrap().strip_prefix("/mail/api/v1").unwrap().to_owned();
    assert_eq!(subjects(&alice.get(&env, &next).await.json()), ["Team budget sync", "Team budget sync"]);
    // Bounds: a window is required and at most a year (366 days); the text is not empty and at most 255 characters.
    assert_eq!(alice.get(&env, "/me/events?$search=budget").await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.get(&env, &q("budget", "2027-01-01", "2028-01-03")).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.get(&env, &q("%22%22", "2027-01-01", "2027-02-01")).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.get(&env, &q(&"a".repeat(256), "2027-01-01", "2027-02-01")).await.status, StatusCode::BAD_REQUEST);
    // Without $search the list is the stored items as before.
    assert_eq!(alice.get(&env, "/me/events").await.json()["value"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn personal_calendars_can_be_created_renamed_and_deleted() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let made = alice.ok(&env, Method::POST, "/me/calendars", Some(json!({"name": "Projects"}))).await;
    let id = made["id"].as_str().unwrap().to_owned();
    assert_eq!(made["name"], "Projects");
    assert_eq!(made["isDefaultCalendar"], false);
    assert_eq!(alice.call(&env, Method::POST, "/me/calendars", Some(json!({"name": "Projects"})), &[]).await.status, StatusCode::CONFLICT);
    for bad in [json!({}), json!({"name": "  "}), json!({"name": "a/b"}), json!({"name": "x".repeat(256)})] {
        assert_eq!(alice.call(&env, Method::POST, "/me/calendars", Some(bad), &[]).await.status, StatusCode::BAD_REQUEST);
    }
    let list = alice.get(&env, "/me/calendars").await.json();
    assert_eq!(list["value"].as_array().unwrap().len(), 2);
    // Events go into it.
    let ev = alice
        .ok(&env, Method::POST, &format!("/me/calendars/{id}/events"), Some(json!({"subject": "Kickoff", "start": {"dateTime": "2027-01-04T09:00:00", "timeZone": "UTC"}, "end": {"dateTime": "2027-01-04T10:00:00", "timeZone": "UTC"}})))
        .await;
    assert_eq!(ev["subject"], "Kickoff");
    let renamed = alice.ok(&env, Method::PATCH, &format!("/me/calendars/{id}"), Some(json!({"name": "Work"}))).await;
    assert_eq!(renamed["name"], "Work");
    // The default calendar stays.
    let default = list["value"].as_array().unwrap().iter().find(|c| c["isDefaultCalendar"] == true).unwrap()["id"].as_str().unwrap().to_owned();
    assert_eq!(alice.call(&env, Method::PATCH, &format!("/me/calendars/{default}"), Some(json!({"name": "Mine"})), &[]).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.call(&env, Method::DELETE, &format!("/me/calendars/{default}"), None, &[]).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.call(&env, Method::DELETE, &format!("/me/calendars/{id}"), None, &[]).await.status, StatusCode::NO_CONTENT);
    assert_eq!(alice.get(&env, &format!("/me/calendars/{id}")).await.status, StatusCode::NOT_FOUND);
    // Another user's session cannot reach it.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert_eq!(bob.get(&env, &format!("/me/calendars/{id}")).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn sharing_a_calendar_sets_the_folder_permissions_that_free_busy_reads() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let d = day(3);
    bob.ok(&env, Method::POST, "/me/events", Some(json!({"subject": "Dentist", "start": {"dateTime": format!("{d}T09:00:00"), "timeZone": "UTC"}, "end": {"dateTime": format!("{d}T10:00:00"), "timeZone": "UTC"}}))).await;
    let sched = |bob_addr: &str| json!({"schedules": [bob_addr], "startTime": {"dateTime": format!("{d}T08:00:00"), "timeZone": "UTC"}, "endTime": {"dateTime": format!("{d}T12:00:00"), "timeZone": "UTC"}});
    // Nothing is shared yet: busy times only.
    let r = alice.ok(&env, Method::POST, "/me/calendar/getSchedule", Some(sched("bob@example.com"))).await;
    assert!(r["value"][0]["scheduleItems"][0].get("subject").is_none());
    // Bob shares the default calendar with Alice, with all details.
    let cal = bob.get(&env, "/me/calendar").await.json()["id"].as_str().unwrap().to_owned();
    assert!(bob.get(&env, &format!("/me/calendars/{cal}/calendarPermissions")).await.json()["value"].as_array().unwrap().is_empty());
    let p = bob.ok(&env, Method::POST, &format!("/me/calendars/{cal}/calendarPermissions"), Some(json!({"emailAddress": {"address": "alice@example.com"}, "role": "read"}))).await;
    assert_eq!(p["role"], "read");
    assert_eq!(p["emailAddress"]["address"], "alice@example.com");
    let r = alice.ok(&env, Method::POST, "/me/calendar/getSchedule", Some(sched("bob@example.com"))).await;
    assert_eq!(r["value"][0]["scheduleItems"][0]["subject"], "Dentist");
    // Limited details: the title and the place but nothing more; changing is a PATCH.
    let p = bob.ok(&env, Method::PATCH, &format!("/me/calendars/{cal}/calendarPermissions/alice@example.com"), Some(json!({"role": "limitedRead"}))).await;
    assert_eq!(p["role"], "limitedRead");
    let list = bob.get(&env, &format!("/me/calendars/{cal}/calendarPermissions")).await.json();
    assert_eq!(list["value"].as_array().unwrap().len(), 1);
    assert_eq!(list["value"][0]["role"], "limitedRead");
    assert_eq!(list["value"][0]["allowedRoles"].as_array().unwrap().len(), 4);
    // Bad input and people that do not exist.
    let url = format!("/me/calendars/{cal}/calendarPermissions");
    assert_eq!(bob.call(&env, Method::POST, &url, Some(json!({"emailAddress": {"address": "alice@example.com"}, "role": "owner"})), &[]).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(bob.call(&env, Method::POST, &url, Some(json!({"emailAddress": {"address": "nobody@example.com"}, "role": "read"})), &[]).await.status, StatusCode::NOT_FOUND);
    assert_eq!(bob.call(&env, Method::POST, &url, Some(json!({"emailAddress": {"address": "bob@example.com"}, "role": "read"})), &[]).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(bob.call(&env, Method::PATCH, &format!("{url}/nobody@example.com"), Some(json!({"role": "read"})), &[]).await.status, StatusCode::NOT_FOUND);
    // A calendar of Alice's is not Bob's to change, and a created calendar allows read and write only.
    let mine = alice.get(&env, "/me/calendar").await.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(bob.call(&env, Method::POST, &format!("/me/calendars/{mine}/calendarPermissions"), Some(json!({"emailAddress": {"address": "bob@example.com"}, "role": "read"})), &[]).await.status, StatusCode::NOT_FOUND);
    let extra = bob.ok(&env, Method::POST, "/me/calendars", Some(json!({"name": "Team"}))).await["id"].as_str().unwrap().to_owned();
    assert_eq!(bob.call(&env, Method::POST, &format!("/me/calendars/{extra}/calendarPermissions"), Some(json!({"emailAddress": {"address": "alice@example.com"}, "role": "freeBusyRead"})), &[]).await.status, StatusCode::BAD_REQUEST);
    // Stopping the sharing removes the entry.
    assert_eq!(bob.call(&env, Method::DELETE, &format!("{url}/alice@example.com"), None, &[]).await.status, StatusCode::NO_CONTENT);
    assert_eq!(bob.call(&env, Method::DELETE, &format!("{url}/alice@example.com"), None, &[]).await.status, StatusCode::NOT_FOUND);
    assert!(bob.get(&env, &url).await.json()["value"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn calendars_of_other_people_are_kept_in_a_list() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    assert!(alice.get(&env, "/me/sharedCalendars").await.json()["value"].as_array().unwrap().is_empty());
    let added = alice.ok(&env, Method::POST, "/me/sharedCalendars", Some(json!({"address": "Bob@Example.com"}))).await;
    assert_eq!(added["id"], "bob@example.com");
    assert_eq!(added["name"], "Bob Example");
    // Twice is once.
    alice.ok(&env, Method::POST, "/me/sharedCalendars", Some(json!({"address": "bob@example.com"}))).await;
    let list = alice.get(&env, "/me/sharedCalendars").await.json();
    assert_eq!(list["value"].as_array().unwrap().len(), 1);
    // Not yourself, nobody, nothing.
    for bad in [json!({"address": "alice@example.com"}), json!({"address": "nobody@example.com"}), json!({})] {
        assert!(!alice.call(&env, Method::POST, "/me/sharedCalendars", Some(bad), &[]).await.status.is_success());
    }
    // The list is the user's own.
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    assert!(bob.get(&env, "/me/sharedCalendars").await.json()["value"].as_array().unwrap().is_empty());
    assert_eq!(alice.call(&env, Method::DELETE, "/me/sharedCalendars/bob@example.com", None, &[]).await.status, StatusCode::NO_CONTENT);
    assert_eq!(alice.call(&env, Method::DELETE, "/me/sharedCalendars/bob@example.com", None, &[]).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_shared_calendar_opens_with_the_rights_it_grants_and_the_invitation_reaches_the_person() {
    let env = env().await;
    let alice = login(&env, "alice@example.com", "alice-pw").await;
    let bob = login(&env, "bob@example.com", "bob-pw").await;
    let d = day(3);
    let at = |h: u32| json!({"dateTime": format!("{d}T{h:02}:00:00"), "timeZone": "UTC"});
    for (subject, private, h) in [("Dentist", false, 9), ("Secret", true, 14)] {
        bob.ok(&env, Method::POST, "/me/events", Some(json!({"subject": subject, "location": {"displayName": "Clinic"}, "sensitivity": if private { "private" } else { "normal" }, "start": at(h), "end": at(h + 1)}))).await;
    }
    let view = format!("/me/sharedCalendars/bob@example.com/calendarView?{}", window(&day(2), &day(5)));
    // Nothing shared: no events (free/busy stays with getSchedule).
    assert_eq!(alice.get(&env, &view).await.status, StatusCode::FORBIDDEN);
    // Free/busy only: still no events.
    let cal = bob.get(&env, "/me/calendar").await.json()["id"].as_str().unwrap().to_owned();
    let url = format!("/me/calendars/{cal}/calendarPermissions");
    let p = bob.ok(&env, Method::POST, &url, Some(json!({"emailAddress": {"address": "alice@example.com"}, "role": "limitedRead"}))).await;
    assert_eq!(p["invitationSent"], true);
    assert_eq!(alice.get(&env, &view).await.status, StatusCode::FORBIDDEN);
    alice.ok(&env, Method::POST, "/me/sharedCalendars", Some(json!({"address": "bob@example.com"}))).await;
    let entry = alice.get(&env, "/me/sharedCalendars").await.json()["value"][0].clone();
    assert_eq!((entry["detail"].as_str(), entry["canEdit"].as_bool()), (Some("schedule"), Some(false)));
    // Reviewer: the events themselves; the private one is "Private appointment" with nothing else.
    bob.ok(&env, Method::PATCH, &format!("{url}/alice@example.com"), Some(json!({"role": "read"}))).await;
    let entry = alice.get(&env, "/me/sharedCalendars").await.json()["value"][0].clone();
    assert_eq!((entry["detail"].as_str(), entry["role"].as_str(), entry["canEdit"].as_bool()), (Some("events"), Some("read"), Some(false)));
    let events = alice.get(&env, &view).await.json();
    let list = events["value"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{events}");
    let dentist = list.iter().find(|e| e["subject"] == "Dentist").unwrap();
    assert_eq!(dentist["location"]["displayName"], "Clinic");
    let secret = list.iter().find(|e| e["subject"] == "Private appointment").unwrap();
    assert_eq!(secret["location"]["displayName"], "");
    assert_eq!(secret["sensitivity"], "private");
    // A Reviewer changes nothing.
    let id = dentist["id"].as_str().unwrap().to_owned();
    let base = "/me/sharedCalendars/bob@example.com/events";
    assert_eq!(alice.call(&env, Method::POST, base, Some(json!({"subject": "Mine", "start": at(11), "end": at(12)})), &[]).await.status, StatusCode::FORBIDDEN);
    assert_eq!(alice.call(&env, Method::PATCH, &format!("{base}/{id}"), Some(json!({"subject": "Changed"})), &[]).await.status, StatusCode::FORBIDDEN);
    assert_eq!(alice.call(&env, Method::DELETE, &format!("{base}/{id}"), None, &[]).await.status, StatusCode::FORBIDDEN);
    assert_eq!(alice.get(&env, &format!("{base}/{id}")).await.json()["subject"], "Dentist");
    // An Editor creates, changes and deletes; a meeting would go out as Bob, which needs SendAs.
    bob.ok(&env, Method::PATCH, &format!("{url}/alice@example.com"), Some(json!({"role": "write"}))).await;
    let entry = alice.get(&env, "/me/sharedCalendars").await.json()["value"][0].clone();
    assert_eq!((entry["role"].as_str(), entry["canEdit"].as_bool()), (Some("write"), Some(true)));
    let made = alice.call(&env, Method::POST, base, Some(json!({"subject": "Lunch", "start": at(11), "end": at(12)})), &[]).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.text());
    let lunch = made.json()["id"].as_str().unwrap().to_owned();
    let meeting = json!({"subject": "Sync", "start": at(15), "end": at(16), "attendees": [{"type": "required", "emailAddress": {"address": "alice@example.com"}}]});
    assert_eq!(alice.call(&env, Method::POST, base, Some(meeting), &[]).await.status, StatusCode::FORBIDDEN);
    assert_eq!(alice.ok(&env, Method::PATCH, &format!("{base}/{lunch}"), Some(json!({"subject": "Late lunch"}))).await["subject"], "Late lunch");
    // It is in Bob's own calendar; the private event stays out of an Editor's hands.
    let mine = bob.get(&env, &format!("/me/calendarView?{}", window(&day(2), &day(5)))).await.json();
    assert!(mine["value"].as_array().unwrap().iter().any(|e| e["subject"] == "Late lunch"));
    let secret_id = secret["id"].as_str().unwrap();
    assert_eq!(alice.call(&env, Method::PATCH, &format!("{base}/{secret_id}"), Some(json!({"subject": "x"})), &[]).await.status, StatusCode::FORBIDDEN);
    assert_eq!(alice.call(&env, Method::DELETE, &format!("{base}/{lunch}"), None, &[]).await.status, StatusCode::NO_CONTENT);
    // An event outside the shared calendar, or of a mailbox nobody shared, is not reachable.
    assert_eq!(alice.get(&env, &format!("/me/sharedCalendars/alice@example.com/calendarView?{}", window(&day(2), &day(5)))).await.status, StatusCode::BAD_REQUEST);
    // Stopping the sharing closes it again.
    assert_eq!(bob.call(&env, Method::DELETE, &format!("{url}/alice@example.com"), None, &[]).await.status, StatusCode::NO_CONTENT);
    assert_eq!(alice.get(&env, &view).await.status, StatusCode::FORBIDDEN);
    // The invitations are IPM.Sharing messages with the metadata attachment Outlook reads.
    let inbox = alice.get(&env, "/me/mailFolders/inbox/messages").await.json();
    let sharing: Vec<&Value> = inbox["value"].as_array().unwrap().iter().filter(|m| m["itemClass"] == "IPM.Sharing").collect();
    assert_eq!(sharing.len(), 3, "{inbox}");
    assert_eq!(sharing[0]["from"]["emailAddress"]["address"], "bob@example.com");
    let id = sharing[0]["id"].as_str().unwrap();
    let atts = alice.get(&env, &format!("/me/messages/{id}/attachments")).await.json();
    assert!(atts["value"].as_array().unwrap().iter().any(|a| a["name"] == "sharing_metadata.xml"), "{atts}");
}
