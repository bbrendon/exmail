//! ActiveSync calendar item attachments (16.0 and later): `AirSyncBase:Attachments` of appointments and exceptions,
//! `16:E:` FileReference fetches and the client's attachment Add / Delete in Sync.
#![allow(dead_code)]


use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::{FolderRole, Store};
use ex_wbxml::{
    Element, decode, encode,
    tags::{
        airsync as a, airsyncbase as ab, calendar as cal, folderhierarchy as fh, itemoperations as io,
    },
};
use std::sync::Arc;
use tower::ServiceExt;

#[allow(dead_code)]
const MSG: &[u8] = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: Hello there\r\nMessage-ID: <1@example.com>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nBody text\r\n";
#[allow(dead_code)]
const MSG_ATT: &[u8] = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: With attachment\r\nMessage-ID: <2@example.com>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n--b\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\nContent-Disposition: attachment; filename=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8gd29ybGQ=\r\n--b--\r\n";

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    app: Router,
    ews: Router,
    bob: i64,
    alice: i64,
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn xml(&self) -> Element {
        assert_eq!(self.status, StatusCode::OK, "body: {:?}", String::from_utf8_lossy(&self.body));
        decode(&self.body).unwrap_or_else(|e| panic!("bad wbxml {e}: {:02x?}", self.body))
    }
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    let bob = store.create_account("bob@example.com", "Bob", Some(&hash)).await.unwrap();
    let alice = store.create_account("alice@example.com", "Alice", Some(&hash)).await.unwrap();
    store.add_address(bob.id, "robert@example.com").await.unwrap();
    let config = Config {
        hostname: "mail.example.com".into(),
        domains: vec!["example.com".into()],
        data_dir: dir.path().to_path_buf(),
        listen: Default::default(),
        tls: None,
        storage: Default::default(),
        ldap: None,
        proxy: Default::default(),
        antispam: Default::default(),
        dns: Default::default(),
        owa: Default::default(),
        address_book: Default::default(),
        ecp: Default::default(),
        oidc: None,
        kerberos: None,
        webmail: Default::default(),
        logging: Default::default(),
        activesync: Default::default(),
        eas_client_cert: Default::default(),
    };
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let ews_state = state.clone();
    let app = Router::new().fallback(move |req: axum::extract::Request| {
        let state = state.clone();
        async move { ex_eas::handle(state, req).await }
    });
    let ews = Router::new().fallback(move |req: axum::extract::Request| {
        let state = ews_state.clone();
        async move { ex_ews::handle(state, req).await }
    });
    Env { _dir: dir, store, app, ews, bob: bob.id, alice: alice.id }
}

fn basic(user: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:secret")))
}

impl Env {
    async fn send(&self, req: Request<Body>) -> Resp {
        let r = self.app.clone().oneshot(req).await.unwrap();
        let (parts, body) = r.into_parts();
        let body = axum::body::to_bytes(body, 1 << 26).await.unwrap().to_vec();
        Resp { status: parts.status, headers: parts.headers, body }
    }

    fn post_req(user: &str, cmd: &str, version: &str, device: &str, body: Option<&Element>) -> Request<Body> {
        let mut b = Request::builder()
            .method("POST")
            .uri(format!("/Microsoft-Server-ActiveSync?Cmd={cmd}&User={user}&DeviceId={device}&DeviceType=iPhone"))
            .header(header::AUTHORIZATION, basic(user))
            .header("MS-ASProtocolVersion", version);
        let data = match body {
            Some(e) => {
                b = b.header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml");
                encode(e)
            }
            None => Vec::new(),
        };
        b.body(Body::from(data)).unwrap()
    }

    /// POST as bob on device DEV1 with protocol 14.1.
    async fn cmd(&self, cmd: &str, body: &Element) -> Resp {
        self.cmd_v("14.1", cmd, body).await
    }

    async fn cmd_v(&self, version: &str, cmd: &str, body: &Element) -> Resp {
        self.send(Self::post_req("bob@example.com", cmd, version, "DEV1", Some(body))).await
    }
}

// ---------------------------------------------------------------------- element helpers

fn t(tag: ex_wbxml::Tag, v: impl ToString) -> Element {
    Element::text(tag, v)
}

fn foldersync(key: &str) -> Element {
    Element::new(fh::FOLDER_SYNC).with(t(fh::SYNC_KEY, key))
}

fn folder_map(resp: &Element) -> std::collections::HashMap<String, String> {
    let changes = resp.find(fh::CHANGES).unwrap();
    changes.find_all(fh::ADD).map(|f| (f.text_of(fh::DISPLAY_NAME).unwrap().to_owned(), f.text_of(fh::SERVER_ID).unwrap().to_owned())).collect()
}

fn body_opts() -> Element {
    Element::new(a::OPTIONS).with(Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 1)).with(t(ab::TRUNCATION_SIZE, 5000)))
}

fn coll(key: impl ToString, id: &str, extra: Vec<Element>) -> Element {
    Element::new(a::COLLECTION).with(t(a::SYNC_KEY, key)).with(t(a::COLLECTION_ID, id)).with_all(extra)
}

fn sync_req(colls: Vec<Element>) -> Element {
    Element::new(a::SYNC).with(Element::new(a::COLLECTIONS).with_all(colls))
}

fn first_coll(resp: &Element) -> &Element {
    resp.find(a::COLLECTIONS).unwrap().find(a::COLLECTION).unwrap()
}

fn key_of(coll: &Element) -> String {
    coll.text_of(a::SYNC_KEY).unwrap().to_owned()
}

/// FolderSync as bob and returns the short id of Inbox etc.
async fn folder_ids(e: &Env) -> std::collections::HashMap<String, String> {
    let r = e.cmd("FolderSync", &foldersync("0")).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    folder_map(&r)
}

/// Syncs a collection from key 0 and returns (key, response collection of the first data sync).
async fn prime(e: &Env, id: &str, opts: Vec<Element>) -> (String, Element) {
    let r = e.cmd("Sync", &sync_req(vec![coll(0, id, opts.clone())])).await.xml();
    let k = key_of(first_coll(&r));
    let mut extra = vec![t(a::GET_CHANGES, 1)];
    extra.extend(opts);
    // Options equal to the cached ones and nothing new is a "null sync" (empty answer): send different ones.
    if !extra.iter().any(|x| x.tag == a::OPTIONS) {
        extra.push(body_opts());
    }
    let r2 = e.cmd("Sync", &sync_req(vec![coll(&k, id, extra)])).await;
    if r2.body.is_empty() {
        // Same Options and nothing new: a null sync, the key stays.
        return (k.clone(), Element::new(a::COLLECTION).with(t(a::SYNC_KEY, &k)).with(t(a::STATUS, 1)));
    }
    let r2 = r2.xml();
    let c = first_coll(&r2).clone();
    (key_of(&c), c)
}


const PACIFIC: &str = "4AEAAFAAYQBjAGkAZgBpAGMAIABTAHQAYQBuAGQAYQByAGQAIABUAGkAbQBlAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAsAAAABAAIAAAAAAAAAAAAAAFAAYQBjAGkAZgBpAGMAIABTAHQAYQBuAGQAYQByAGQAIABUAGkAbQBlAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMAAAACAAIAAAAAAAAAxP///w==";

fn att_add(client_id: &str, name: &str, content: &[u8]) -> Element {
    Element::new(ab::ADD)
        .with(t(ab::CLIENT_ID, client_id))
        .with(t(ab::DISPLAY_NAME, name))
        .with(t(ab::METHOD, 1))
        .with(t(ab::CONTENT_TYPE, "text/plain"))
        .with(Element::opaque(ab::CONTENT, content.to_vec()))
}

fn meeting_data(attachments: Vec<Element>) -> Element {
    Element::new(a::APPLICATION_DATA)
        .with(t(cal::TIME_ZONE, PACIFIC))
        .with(t(cal::ALL_DAY_EVENT, 0))
        .with(t(cal::BUSY_STATUS, 2))
        .with(t(cal::END_TIME, "20270104T190000Z"))
        .with(t(cal::SENSITIVITY, 0))
        .with(t(cal::SUBJECT, "planning"))
        .with(t(cal::START_TIME, "20270104T180000Z"))
        .with(t(cal::MEETING_STATUS, 0))
        .with_all((!attachments.is_empty()).then(|| Element::new(ab::ATTACHMENTS).with_all(attachments)))
}

async fn sync_cmd(e: &Env, version: &str, key: &str, cal_id: &str, cmd: Element) -> Element {
    let body = sync_req(vec![coll(key, cal_id, vec![t(a::GET_CHANGES, 0), Element::new(a::COMMANDS).with(cmd)])]);
    e.cmd_v(version, "Sync", &body).await.xml()
}

/// ItemOperations Fetch of a FileReference: (status, data base64, content type).
async fn fetch_ref(e: &Env, version: &str, fr: &str) -> (String, Option<String>, Option<String>) {
    let req = Element::new(io::ITEM_OPERATIONS).with(Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(ab::FILE_REFERENCE, fr)));
    let r = e.cmd_v(version, "ItemOperations", &req).await.xml();
    let f = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap();
    let props = f.find(io::PROPERTIES);
    (
        f.text_of(io::STATUS).unwrap().to_owned(),
        props.and_then(|p| p.find(io::DATA)).and_then(|d| d.text.clone()),
        props.and_then(|p| p.text_of(ab::CONTENT_TYPE)).map(str::to_owned),
    )
}

/// ItemOperations Fetch of a calendar item by ServerId: its ApplicationData.
async fn fetch_item(e: &Env, version: &str, cal_id: &str, sid: &str) -> Element {
    let req = Element::new(io::ITEM_OPERATIONS).with(
        Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(a::SERVER_ID, sid)).with(t(a::COLLECTION_ID, cal_id)),
    );
    let r = e.cmd_v(version, "ItemOperations", &req).await.xml();
    let f = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap();
    f.find(io::PROPERTIES).unwrap_or_else(|| panic!("{}", r.to_xml())).clone()
}

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

/// A client adds attachments with a new appointment, fetches them by the FileReference the answer carries, then
/// changes the item (adds one, deletes one).
#[tokio::test]
async fn calendar_attachments_are_added_rendered_fetched_changed_and_deleted() {
    let e = env().await;
    let cal_id = folder_ids(&e).await["Calendar"].clone();
    let r = e.cmd_v("16.1", "Sync", &sync_req(vec![coll(0, &cal_id, vec![])])).await.xml();
    let key = key_of(first_coll(&r));
    let add = Element::new(a::ADD).with(t(a::CLIENT_ID, "c1")).with(meeting_data(vec![att_add("a1", "agenda.txt", b"agenda text"), att_add("a2", "notes.txt", b"notes")]));
    let r = sync_cmd(&e, "16.1", &key, &cal_id, add).await;
    let c = first_coll(&r);
    let resp = c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap();
    assert_eq!(resp.text_of(a::STATUS), Some("1"));
    let sid = resp.text_of(a::SERVER_ID).unwrap().to_owned();
    let mut key = key_of(c);
    // The answer: UID, then the FileReference of every added attachment under its ClientId.
    let app = resp.find(a::APPLICATION_DATA).unwrap();
    assert!(app.has(cal::UID));
    let answered: Vec<(&str, &str)> = app.find(ab::ATTACHMENTS).unwrap().find_all(ab::ATTACHMENT).map(|x| (x.text_of(ab::CLIENT_ID).unwrap(), x.text_of(ab::FILE_REFERENCE).unwrap())).collect();
    assert_eq!(answered.len(), 2);
    assert_eq!(answered[0].0, "a1");
    assert!(answered[0].1.starts_with("16%3aE%3a") && !answered[0].1.contains(':'), "{}", answered[0].1);
    let (first_ref, second_ref) = (answered[0].1.to_owned(), answered[1].1.to_owned());

    // Fetching the reference serves the content.
    let (status, data, ctype) = fetch_ref(&e, "16.1", &first_ref).await;
    assert_eq!((status.as_str(), data, ctype.as_deref()), ("1", Some(b64("agenda text")), Some("text/plain")));
    assert_eq!(fetch_ref(&e, "16.1", &second_ref).await.1, Some(b64("notes")));
    // Before 16.0 the reference is a mail reference and does not decode: Sync_TooManyFolders.
    assert_eq!(fetch_ref(&e, "14.1", &first_ref).await.0, "15");
    // Well-formed but naming nothing: 6; not decodable: 15.
    assert_eq!(fetch_ref(&e, "16.1", "16%3aE%3aAAAA%3a0").await.0, "6");
    assert_eq!(fetch_ref(&e, "16.1", "16%3aE%3a%21%3a0").await.0, "15");
    let (item, _) = (e.store.items(e.bob, e.store.folder_by_role(e.bob, FolderRole::Calendar).await.unwrap().id).await.unwrap().remove(0), ());
    let event = first_ref.split("%3a").nth(2).unwrap().to_owned();
    assert_eq!(fetch_ref(&e, "16.1", &format!("16%3aE%3a{event}%3a9")).await.0, "6", "no such attachment");
    assert_eq!(ex_pim::CalendarItem::from_props(&item.props).attachments.len(), 2);

    // The item shows them at 16.1 (last in the schema order, Method 1, size) and not at 14.1.
    let props = fetch_item(&e, "16.1", &cal_id, &sid).await;
    let list = props.find(ab::ATTACHMENTS).expect("Attachments");
    let x = list.find_all(ab::ATTACHMENT).next().unwrap();
    assert_eq!(x.text_of(ab::DISPLAY_NAME), Some("agenda.txt"));
    assert_eq!(x.text_of(ab::FILE_REFERENCE), Some(first_ref.as_str()));
    assert_eq!(x.text_of(ab::METHOD), Some("1"));
    assert_eq!(x.text_of(ab::ESTIMATED_DATA_SIZE), Some("11"));

    // Change: delete the first attachment, add another. A reference of another event is refused (6).
    let foreign = format!("16%3aE%3a{}%3a0", b64("999"));
    let bad = Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(Element::new(a::APPLICATION_DATA).with(Element::new(ab::ATTACHMENTS).with(Element::new(ab::DELETE).with(t(ab::FILE_REFERENCE, foreign)))));
    let r = sync_cmd(&e, "16.1", &key, &cal_id, bad).await;
    key = key_of(first_coll(&r));
    assert_eq!(first_coll(&r).find(a::RESPONSES).unwrap().find(a::CHANGE).unwrap().text_of(a::STATUS), Some("6"));
    // A method other than 1 (a file) cannot be added.
    let mut other = att_add("a9", "x", b"x");
    other.children.retain(|c| c.tag != ab::METHOD);
    other.push(t(ab::METHOD, 5));
    let bad = Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(Element::new(a::APPLICATION_DATA).with(Element::new(ab::ATTACHMENTS).with(other)));
    let r = sync_cmd(&e, "16.1", &key, &cal_id, bad).await;
    key = key_of(first_coll(&r));
    assert_eq!(first_coll(&r).find(a::RESPONSES).unwrap().find(a::CHANGE).unwrap().text_of(a::STATUS), Some("6"));

    let change = Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(
        Element::new(a::APPLICATION_DATA).with(
            Element::new(ab::ATTACHMENTS)
                .with(Element::new(ab::DELETE).with(t(ab::FILE_REFERENCE, &first_ref)))
                .with(att_add("a3", "minutes.txt", b"minutes")),
        ),
    );
    let r = sync_cmd(&e, "16.1", &key, &cal_id, change).await;
    let resp = first_coll(&r).find(a::RESPONSES).unwrap().find(a::CHANGE).expect("a Change that adds attachments is answered");
    assert_eq!(resp.text_of(a::STATUS), Some("1"));
    let added = resp.find(a::APPLICATION_DATA).unwrap().find(ab::ATTACHMENTS).unwrap().find(ab::ATTACHMENT).unwrap();
    assert_eq!(added.text_of(ab::CLIENT_ID), Some("a3"));
    let new_ref = added.text_of(ab::FILE_REFERENCE).unwrap().to_owned();
    assert_eq!(fetch_ref(&e, "16.1", &new_ref).await.1, Some(b64("minutes")));
    let props = fetch_item(&e, "16.1", &cal_id, &sid).await;
    let names: Vec<&str> = props.find(ab::ATTACHMENTS).unwrap().find_all(ab::ATTACHMENT).map(|x| x.text_of(ab::DISPLAY_NAME).unwrap()).collect();
    assert_eq!(names, ["notes.txt", "minutes.txt"]);
    // The reference the client cached for the second attachment still names it after the first one was deleted
    // (The attachment id is the attachment's own, not its place in the list) ...
    assert_eq!(fetch_ref(&e, "16.1", &second_ref).await.1, Some(b64("notes")));
    // ... the deleted one is gone (6: well-formed, names nothing) ...
    assert_eq!(fetch_ref(&e, "16.1", &first_ref).await.0, "6");
    // ... and a Delete of the deleted attachment's reference is dropped without an answer and removes nothing.
    let key2 = key_of(first_coll(&r));
    let stale = Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(Element::new(a::APPLICATION_DATA).with(Element::new(ab::ATTACHMENTS).with(Element::new(ab::DELETE).with(t(ab::FILE_REFERENCE, &first_ref)))));
    let r2 = sync_cmd(&e, "16.1", &key2, &cal_id, stale).await;
    assert!(first_coll(&r2).find(a::RESPONSES).is_none(), "{}", r2.to_xml());
    let props = fetch_item(&e, "16.1", &cal_id, &sid).await;
    assert_eq!(props.find(ab::ATTACHMENTS).unwrap().find_all(ab::ATTACHMENT).count(), 2);
    // A Delete by the cached reference of the second attachment removes exactly that one.
    let del = Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(Element::new(a::APPLICATION_DATA).with(Element::new(ab::ATTACHMENTS).with(Element::new(ab::DELETE).with(t(ab::FILE_REFERENCE, &second_ref)))));
    let r2 = sync_cmd(&e, "16.1", &key_of(first_coll(&r2)), &cal_id, del).await;
    let props = fetch_item(&e, "16.1", &cal_id, &sid).await;
    let names: Vec<&str> = props.find(ab::ATTACHMENTS).unwrap().find_all(ab::ATTACHMENT).map(|x| x.text_of(ab::DISPLAY_NAME).unwrap()).collect();
    assert_eq!(names, ["minutes.txt"]);
    assert_eq!(fetch_ref(&e, "16.1", &new_ref).await.1, Some(b64("minutes")));
    let r = r2;
    // A Change without Attachments leaves them alone.
    let r = sync_cmd(&e, "16.1", &key_of(first_coll(&r)), &cal_id, Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(meeting_data(vec![]).with(t(cal::LOCATION, "x")))).await;
    let _ = r;
    let props = fetch_item(&e, "16.1", &cal_id, &sid).await;
    assert_eq!(props.find(ab::ATTACHMENTS).unwrap().find_all(ab::ATTACHMENT).count(), 1);
}

/// An occurrence of a series gets its own attachment through a Change with InstanceId; the exception shows it, and the
/// reference names the occurrence's event.
#[tokio::test]
async fn exception_attachments_are_added_by_instance_and_fetched() {
    let e = env().await;
    let cal_id = folder_ids(&e).await["Calendar"].clone();
    let r = e.cmd_v("16.1", "Sync", &sync_req(vec![coll(0, &cal_id, vec![])])).await.xml();
    let key = key_of(first_coll(&r));
    let data = meeting_data(vec![att_add("s1", "series.txt", b"series")])
        .with(Element::new(cal::RECURRENCE).with(t(cal::TYPE, 1)).with(t(cal::DAY_OF_WEEK, 2)).with(t(cal::INTERVAL, 1)).with(t(cal::OCCURRENCES, 4)));
    let r = sync_cmd(&e, "16.1", &key, &cal_id, Element::new(a::ADD).with(t(a::CLIENT_ID, "c1")).with(data)).await;
    let c = first_coll(&r);
    let sid = c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
    let key = key_of(c);
    let change = Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(t(ab::INSTANCE_ID, "20270111T180000Z")).with(
        Element::new(a::APPLICATION_DATA)
            .with(t(cal::ALL_DAY_EVENT, 0))
            .with(t(cal::BUSY_STATUS, 2))
            .with(t(cal::END_TIME, "20270111T190000Z"))
            .with(t(cal::SENSITIVITY, 0))
            .with(t(cal::SUBJECT, "planning (moved)"))
            .with(t(cal::START_TIME, "20270111T180000Z"))
            .with(Element::new(ab::ATTACHMENTS).with(att_add("x1", "occurrence.txt", b"only this one"))),
    );
    let r = sync_cmd(&e, "16.1", &key, &cal_id, change).await;
    let resp = first_coll(&r).find(a::RESPONSES).unwrap().find(a::CHANGE).expect("answered");
    assert_eq!(resp.text_of(ab::INSTANCE_ID), Some("20270111T180000Z"));
    let occ_ref = resp.find(a::APPLICATION_DATA).unwrap().find(ab::ATTACHMENTS).unwrap().find(ab::ATTACHMENT).unwrap().text_of(ab::FILE_REFERENCE).unwrap().to_owned();
    // The exception lists the series' attachment and its own, under its own event id; the series keeps one.
    let props = fetch_item(&e, "16.1", &cal_id, &sid).await;
    assert_eq!(props.find(ab::ATTACHMENTS).unwrap().find_all(ab::ATTACHMENT).count(), 1);
    let exc = props.find(cal::EXCEPTIONS).unwrap().find(cal::EXCEPTION).unwrap();
    let own: Vec<&Element> = exc.find(ab::ATTACHMENTS).expect("the exception's attachments").find_all(ab::ATTACHMENT).collect();
    assert_eq!(own.len(), 2);
    assert_eq!(own[1].text_of(ab::FILE_REFERENCE), Some(occ_ref.as_str()));
    assert_eq!(fetch_ref(&e, "16.1", &occ_ref).await.1, Some(b64("only this one")));
}
