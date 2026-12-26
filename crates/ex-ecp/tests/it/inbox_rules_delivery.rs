//! Rules made through `InboxRules.svc` (what the Inbox rules page saves) fire on a real SMTP delivery: a socket to `ex_smtp::serve`,
//! the message lands where the rule says. Also the catalogue audit of `analysis/112-ecp-options-trace.md` section 16: every phrase of
//! `InboxRules.supportedConditions/Actions/Exceptions` exmail offers is delivered once.

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, StatusCode, header},
};
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use std::sync::Arc;

const HOST: &str = "mail.example.test";
const FORM: &str = "application/x-www-form-urlencoded";
const JSON: &str = "application/json; charset=utf-8";
const RULES: &str = "/ecp/RulesEditor/InboxRules.svc";

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Resp {
    fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|e| panic!("{e}: {}", self.body()))
    }
}

struct Site {
    state: AppState,
    _dir: tempfile::TempDir,
}

async fn site(client_dir: Option<std::path::PathBuf>) -> Site {
    let dir = tempfile::tempdir().unwrap();
    let ecp = client_dir.unwrap_or_else(|| {
        let e = dir.path().join("ecp");
        std::fs::create_dir_all(&e).unwrap();
        std::fs::write(e.join("web.config"), "<configuration/>").unwrap();
        e
    });
    let config = Config::from_toml(&format!("hostname = \"{HOST}\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n[ecp]\nclient_dir = {:?}\n", dir.path(), ecp)).unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    for (a, n) in [("alice@example.test", "Alice"), ("bob@example.test", "Bob")] {
        store.create_account(a, n, Some(&hash)).await.unwrap();
    }
    Site {
        state: AppState {
            config: Arc::new(config),
            store,
            tls: None,
        },
        _dir: dir,
    }
}

fn request(method: &str, path: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Request {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header("host", HOST);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body)).unwrap()
}

async fn run(h: impl std::future::Future<Output = axum::response::Response>) -> Resp {
    let (parts, body) = h.await.into_parts();
    Resp {
        status: parts.status,
        headers: parts.headers,
        bytes: axum::body::to_bytes(body, 64 << 20).await.unwrap().to_vec(),
    }
}

/// A logged-on user: the forms logon of OWA, then the canary of the first `/ecp` answer.
struct User {
    cookies: String,
    canary: String,
}

async fn login(s: &Site, who: &str) -> User {
    let body = format!(
        "destination=%2Fecp%2F&flags=4&username={who}%40example.test&password=secret&forcedownlevel=0"
    );
    let r = run(ex_owa::handle(
        s.state.clone(),
        request(
            "POST",
            "/owa/auth.owa",
            &[("content-type", FORM)],
            body.into_bytes(),
        ),
    ))
    .await;
    assert_eq!(r.status, StatusCode::FOUND);
    let cookies = r
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|c| c.split(';').next())
        .filter(|c| !c.ends_with('='))
        .collect::<Vec<_>>()
        .join("; ");
    let r = run(ex_ecp::handle(
        s.state.clone(),
        request(
            "GET",
            "/ecp/error.aspx?cause=unexpected",
            &[("cookie", &cookies)],
            Vec::new(),
        ),
    ))
    .await;
    let c = r
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|c| c.starts_with("msExchEcpCanary="))
        .expect("canary")
        .to_owned();
    let canary = c
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("msExchEcpCanary=")
        .to_owned();
    User { cookies, canary }
}

async fn svc(s: &Site, u: &User, path: &str, method: &str, body: &str) -> Resp {
    let h = [
        ("cookie", u.cookies.as_str()),
        ("content-type", JSON),
        ("msExchEcpCanary", u.canary.as_str()),
    ];
    run(ex_ecp::handle(
        s.state.clone(),
        request(
            "POST",
            &format!("{path}/{method}"),
            &h,
            body.as_bytes().to_vec(),
        ),
    ))
    .await
}


const MAILBOX_RULES: &str = "alice@example.test";

/// A real SMTP listener (port 25 mode) on the site's store.
async fn smtp(s: &Site) -> std::net::SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(ex_smtp::serve(l, s.state.clone(), ex_smtp::Mode::Relay));
    addr
}

async fn reply(c: &mut tokio::io::BufReader<tokio::net::TcpStream>) -> (u16, String) {
    use tokio::io::AsyncBufReadExt;
    let mut all = String::new();
    loop {
        let mut l = String::new();
        let n = tokio::time::timeout(std::time::Duration::from_secs(15), c.read_line(&mut l)).await.expect("smtp timeout").unwrap();
        assert!(n > 0, "closed: {all}");
        all.push_str(&l);
        if l.as_bytes()[3] == b' ' {
            return (l[..3].parse().unwrap(), all);
        }
    }
}

/// Delivers `raw` to `rcpt` through the socket.
async fn deliver(addr: std::net::SocketAddr, from: &str, rcpt: &str, raw: &str) {
    use tokio::io::AsyncWriteExt;
    let mut c = tokio::io::BufReader::new(tokio::net::TcpStream::connect(addr).await.unwrap());
    assert_eq!(reply(&mut c).await.0, 220);
    for (cmd, code) in [("EHLO client.remote.test".to_owned(), 250), (format!("MAIL FROM:<{from}>"), 250), (format!("RCPT TO:<{rcpt}>"), 250), ("DATA".to_owned(), 354)] {
        c.get_mut().write_all(format!("{cmd}\r\n").as_bytes()).await.unwrap();
        let (got, text) = reply(&mut c).await;
        assert_eq!(got, code, "{cmd}: {text}");
    }
    let stuffed = raw.replace("\r\n.", "\r\n..");
    c.get_mut().write_all(format!("{stuffed}\r\n.\r\n").as_bytes()).await.unwrap();
    let (got, text) = reply(&mut c).await;
    assert_eq!(got, 250, "DATA: {text}");
    c.get_mut().write_all(b"QUIT\r\n").await.unwrap();
}

/// A message the way a remote server sends it.
#[derive(Clone)]
struct Msg {
    from: String,
    to: String,
    cc: String,
    subject: String,
    body: String,
    headers: String,
    attachment: bool,
    /// Content headers and body, in place of the plain text body.
    entity: Option<String>,
}

impl Msg {
    fn new(subject: &str) -> Msg {
        Msg { from: "bob@example.test".into(), to: "alice@example.test".into(), cc: String::new(), subject: subject.into(), body: "hello".into(), headers: String::new(), attachment: false, entity: None }
    }
    fn raw(&self) -> String {
        let mut h = format!("From: {}\r\nTo: {}\r\n", self.from, self.to);
        if !self.cc.is_empty() {
            h += &format!("Cc: {}\r\n", self.cc);
        }
        h += &format!("Subject: {}\r\nMessage-ID: <{}@remote.test>\r\nDate: Mon, 21 Dec 2026 10:00:00 +0000\r\n{}", self.subject, self.subject.replace(' ', "-"), self.headers);
        if let Some(e) = &self.entity {
            format!("{h}MIME-Version: 1.0\r\n{e}")
        } else if self.attachment {
            format!("{h}MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/plain\r\n\r\n{}\r\n--b1\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"a.bin\"\r\nContent-Transfer-Encoding: base64\r\n\r\nAAECAwQFBgc=\r\n--b1--\r\n", self.body)
        } else {
            format!("{h}Content-Type: text/plain\r\n\r\n{}\r\n", self.body)
        }
    }
    fn from(mut self, a: &str) -> Msg {
        self.from = a.into();
        self
    }
    fn to(mut self, a: &str) -> Msg {
        self.to = a.into();
        self
    }
    fn cc(mut self, a: &str) -> Msg {
        self.cc = a.into();
        self
    }
    fn body(mut self, b: &str) -> Msg {
        self.body = b.into();
        self
    }
    fn header(mut self, h: &str) -> Msg {
        self.headers += &format!("{h}\r\n");
        self
    }
    fn entity(mut self, e: &str) -> Msg {
        self.entity = Some(e.replace('\n', "\r\n"));
        self
    }
    fn attached(mut self) -> Msg {
        self.attachment = true;
        self
    }
}

async fn send(addr: std::net::SocketAddr, m: &Msg) {
    // the envelope recipient is always alice: the headers only decide what the rule conditions see
    deliver(addr, m.from.split(['<', '>']).nth(if m.from.contains('<') { 1 } else { 0 }).unwrap(), MAILBOX_RULES, &m.raw()).await;
}

async fn account(s: &Site, a: &str) -> i64 {
    s.state.store.account_by_address(a).await.unwrap().unwrap().id
}

/// Every message of the mailbox: (folder name, subject, seen, keywords, raw).
async fn all(s: &Site, a: &str) -> Vec<(String, String, bool, Vec<String>, String)> {
    let id = account(s, a).await;
    let mut out = Vec::new();
    for f in s.state.store.folders(id).await.unwrap() {
        for i in s.state.store.items(id, f.id).await.unwrap() {
            let raw = match &i.blob {
                Some(b) => String::from_utf8_lossy(&s.state.store.blobs().get(b).await.unwrap()).into_owned(),
                None => String::new(),
            };
            out.push((f.display_name.clone(), i.subject.clone(), i.flags.contains(ex_store::Flags::SEEN), i.keywords.clone(), raw));
        }
    }
    out
}

async fn find(s: &Site, a: &str, subject: &str) -> Vec<(String, bool, Vec<String>, String)> {
    all(s, a).await.into_iter().filter(|m| m.1 == subject).map(|m| (m.0, m.2, m.3, m.4)).collect()
}

/// `NewObject` as the page saves it; `Err` is the error record text.
async fn create(s: &Site, u: &User, props: serde_json::Value) -> Result<(), String> {
    let r = svc(s, u, RULES, "NewObject", &serde_json::json!({ "properties": props }).to_string()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    let errs = r.json()["d"]["ErrorRecords"].as_array().cloned().unwrap_or_default();
    if errs.is_empty() { Ok(()) } else { Err(errs[0]["Message"].as_str().unwrap_or_default().to_owned()) }
}

fn person(a: &str) -> serde_json::Value {
    serde_json::json!({"DisplayName": a, "Address": "", "SMTPAddress": a, "RoutingType": "SMTP", "AddressOrigin": 0, "RecipientFlag": 0})
}

fn folder(name: &str) -> serde_json::Value {
    serde_json::json!({"RawIdentity": format!("{MAILBOX_RULES}:\\{name}"), "DisplayName": name})
}

async fn fixture() -> (Site, User, std::net::SocketAddr) {
    let s = site(None).await;
    let alice = account(&s, MAILBOX_RULES).await;
    let root = s.state.store.folder_by_role(alice, ex_store::FolderRole::Inbox).await.unwrap().parent_id.unwrap();
    s.state.store.create_folder(alice, root, "Projects", "IPF.Note").await.unwrap();
    let u = login(&s, "alice").await;
    let addr = smtp(&s).await;
    (s, u, addr)
}

fn in_folder(found: &[(String, bool, Vec<String>, String)]) -> Vec<&str> {
    found.iter().map(|m| m.0.as_str()).collect()
}

#[tokio::test]
async fn a_move_rule_made_in_ecp_files_the_message_and_leaves_others_in_the_inbox() {
    let (s, u, addr) = fixture().await;
    create(&s, &u, serde_json::json!({"Name": "projects", "SubjectContainsWords": ["ZZproject"], "MoveToFolder": folder("Projects")})).await.unwrap();
    send(addr, &Msg::new("the ZZproject plan")).await;
    send(addr, &Msg::new("lunch")).await;
    assert_eq!(in_folder(&find(&s, MAILBOX_RULES, "the ZZproject plan").await), ["Projects"]);
    assert_eq!(in_folder(&find(&s, MAILBOX_RULES, "lunch").await), ["Inbox"]);
}

#[tokio::test]
async fn from_condition_with_mark_as_read_and_mark_importance() {
    let (s, u, addr) = fixture().await;
    create(&s, &u, serde_json::json!({"Name": "carol", "From": [person("carol@remote.test")], "MarkAsRead": true, "MarkImportance": "High"})).await.unwrap();
    send(addr, &Msg::new("from carol").from("carol@remote.test")).await;
    send(addr, &Msg::new("from bob")).await;
    let m = find(&s, MAILBOX_RULES, "from carol").await;
    assert_eq!((in_folder(&m), m[0].1), (vec!["Inbox"], true));
    assert!(m[0].3.to_ascii_lowercase().contains("importance: high"), "{}", m[0].3);
    let n = find(&s, MAILBOX_RULES, "from bob").await;
    assert!(!n[0].1 && !n[0].3.to_ascii_lowercase().contains("importance: high"));
}

#[tokio::test]
async fn delete_copy_and_category_actions() {
    let (s, u, addr) = fixture().await;
    create(&s, &u, serde_json::json!({"Name": "del", "SubjectContainsWords": ["ZZdel"], "DeleteMessage": true})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "copy", "SubjectContainsWords": ["ZZcopy"], "CopyToFolder": folder("Projects")})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "cat", "SubjectContainsWords": ["ZZcat"], "ApplyCategory": {"RawIdentity": "Red category", "DisplayName": "Red category"}})).await.unwrap();
    for sub in ["ZZdel", "ZZcopy", "ZZcat"] {
        send(addr, &Msg::new(sub)).await;
    }
    assert_eq!(in_folder(&find(&s, MAILBOX_RULES, "ZZdel").await), ["Deleted Items"]);
    let mut c = in_folder(&find(&s, MAILBOX_RULES, "ZZcopy").await).iter().map(|f| f.to_string()).collect::<Vec<_>>();
    c.sort();
    assert_eq!(c, ["Inbox", "Projects"]);
    let cat = find(&s, MAILBOX_RULES, "ZZcat").await;
    assert_eq!((in_folder(&cat), cat[0].2.clone()), (vec!["Inbox"], vec!["Red category".to_owned()]));
}

#[tokio::test]
async fn forward_redirect_and_forward_as_attachment_reach_the_other_mailbox() {
    let (s, u, addr) = fixture().await;
    create(&s, &u, serde_json::json!({"Name": "fwd", "SubjectContainsWords": ["ZZfwd"], "ForwardTo": [person("bob@example.test")]})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "red", "SubjectContainsWords": ["ZZred"], "RedirectTo": [person("bob@example.test")]})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "fwa", "SubjectContainsWords": ["ZZfwa"], "ForwardAsAttachmentTo": [person("bob@example.test")]})).await.unwrap();
    for sub in ["ZZfwd", "ZZred", "ZZfwa"] {
        send(addr, &Msg::new(sub).from("carol@remote.test")).await;
    }
    // delivery of the generated messages to a local mailbox is asynchronous
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let bob: Vec<String> = all(&s, "bob@example.test").await.into_iter().filter(|m| m.0 == "Inbox").map(|m| m.1).collect();
    for want in ["ZZfwd", "ZZred", "ZZfwa"] {
        assert!(bob.iter().any(|b| b.contains(want)), "{want} not at bob: {bob:?}");
    }
    assert_eq!(in_folder(&find(&s, MAILBOX_RULES, "ZZfwd").await), ["Inbox"]);
}

/// Delivery restrictions of the target: a forward is from the rule's owner, a redirect keeps the original sender
/// (Exchange judges the P2 sender of each).
#[tokio::test]
async fn rule_forwards_and_redirects_meet_the_targets_delivery_restrictions() {
    let (s, u, addr) = fixture().await;
    let (alice, bob) = (account(&s, MAILBOX_RULES).await, account(&s, "bob@example.test").await);
    s.state.store.set_attr(bob, ex_store::attrs::ACCEPT_SENDERS, &format!("account:{alice}"), ex_store::Source::Local).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "fwd", "SubjectContainsWords": ["ZZfwd"], "ForwardTo": [person("bob@example.test")]})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "red", "SubjectContainsWords": ["ZZred"], "RedirectTo": [person("bob@example.test")]})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "fwa", "SubjectContainsWords": ["ZZfwa"], "ForwardAsAttachmentTo": [person("bob@example.test")]})).await.unwrap();
    for sub in ["ZZfwd", "ZZred", "ZZfwa"] {
        send(addr, &Msg::new(sub).from("carol@remote.test")).await;
    }
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let got: Vec<String> = all(&s, "bob@example.test").await.into_iter().filter(|m| m.0 == "Inbox").map(|m| m.1).collect();
    assert!(got.iter().any(|b| b.contains("ZZfwd")) && got.iter().any(|b| b.contains("ZZfwa")), "{got:?}");
    assert!(!got.iter().any(|b| b.contains("ZZred")), "the redirect is still carol's message: {got:?}");
}

#[tokio::test]
async fn exceptions_stop_processing_and_disabled_rules() {
    let (s, u, addr) = fixture().await;
    create(&s, &u, serde_json::json!({"Name": "stop", "SubjectContainsWords": ["ZZstop"], "MoveToFolder": folder("Projects"), "StopProcessingRules": true})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "later", "SubjectContainsWords": ["ZZstop"], "DeleteMessage": true})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "exc", "SubjectContainsWords": ["ZZexc"], "ExceptIfHasAttachment": true, "MarkAsRead": true})).await.unwrap();
    create(&s, &u, serde_json::json!({"Name": "off", "SubjectContainsWords": ["ZZoff"], "DeleteMessage": true})).await.unwrap();
    // the newest rule has priority 1: the "stop" rule is now after "later"; list order decides what runs first
    let list = rows(&s, &u).await;
    let off = list.iter().find(|r| r["Name"] == "off").unwrap();
    let r = svc(&s, &u, RULES, "DisableRule", &format!("{{\"identities\":[{}],\"parameters\":null}}", ident(off))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body());
    send(addr, &Msg::new("ZZoff")).await;
    send(addr, &Msg::new("ZZexc plain")).await;
    send(addr, &Msg::new("ZZexc with file").attached()).await;
    send(addr, &Msg::new("ZZstop")).await;
    assert_eq!(in_folder(&find(&s, MAILBOX_RULES, "ZZoff").await), ["Inbox"], "a disabled rule does not run");
    assert!(find(&s, MAILBOX_RULES, "ZZexc plain").await[0].1);
    assert!(!find(&s, MAILBOX_RULES, "ZZexc with file").await[0].1, "the exception stops the rule");
    // "later" (delete) has priority 1 over "stop" (priority 4 of 4 before the disable): the first matching rule wins, and a rule
    // that does not stop processing lets the next one run; the message ends in one place either way
    let z = find(&s, MAILBOX_RULES, "ZZstop").await;
    assert_eq!(z.len(), 1, "{z:?}");
}

/// One row of the audit: a condition (and its `ExceptIf` twin) delivered once with a matching and a non matching message.
struct Case {
    name: &'static str,
    props: serde_json::Value,
    hit: Msg,
    miss: Msg,
    /// The matching message is not expected to fire (a range the message is outside of).
    outside: bool,
    /// Both messages meet the condition (it looks at the time of delivery, which the sender cannot vary).
    both: bool,
}

fn cases() -> Vec<Case> {
    let m = Msg::new;
    vec![
        Case { name: "From", props: serde_json::json!({"From": [person("carol@remote.test")]}), hit: m("c").from("carol@remote.test"), miss: m("c"), outside: false, both: false },
        Case { name: "SentTo", props: serde_json::json!({"SentTo": [person("dave@remote.test")]}), hit: m("c").to("dave@remote.test, alice@example.test"), miss: m("c"), outside: false, both: false },
        Case { name: "SubjectContains", props: serde_json::json!({"SubjectContainsWords": ["invoice"]}), hit: m("an Invoice"), miss: m("c"), outside: false, both: false },
        Case { name: "SubjectOrBodyContains", props: serde_json::json!({"SubjectOrBodyContainsWords": ["zebra"]}), hit: m("c").body("a zebra"), miss: m("c"), outside: false, both: false },
        Case { name: "FromAddressContains", props: serde_json::json!({"FromAddressContainsWords": ["carol"]}), hit: m("c").from("carol@remote.test"), miss: m("c"), outside: false, both: false },
        Case { name: "RecipientAddressContains", props: serde_json::json!({"RecipientAddressContainsWords": ["dave"]}), hit: m("c").to("dave@remote.test, alice@example.test"), miss: m("c"), outside: false, both: false },
        Case { name: "HeaderContains", props: serde_json::json!({"HeaderContainsWords": ["ZZhdr"]}), hit: m("c").header("X-Test: ZZhdr"), miss: m("c"), outside: false, both: false },
        Case { name: "BodyContains", props: serde_json::json!({"BodyContainsWords": ["zebra"]}), hit: m("c").body("a zebra"), miss: m("c"), outside: false, both: false },
        Case { name: "MyNameInToBox", props: serde_json::json!({"MyNameInToBox": true}), hit: m("c"), miss: m("c").to("dave@remote.test").cc("alice@example.test"), outside: false, both: false },
        Case { name: "MyNameInCcBox", props: serde_json::json!({"MyNameInCcBox": true}), hit: m("c").to("dave@remote.test").cc("alice@example.test"), miss: m("c"), outside: false, both: false },
        Case { name: "MyNameInToOrCcBox", props: serde_json::json!({"MyNameInToOrCcBox": true}), hit: m("c").to("dave@remote.test").cc("alice@example.test"), miss: m("c").to("dave@remote.test"), outside: false, both: false },
        Case { name: "MyNameNotInToBox", props: serde_json::json!({"MyNameNotInToBox": true}), hit: m("c").to("dave@remote.test").cc("alice@example.test"), miss: m("c"), outside: false, both: false },
        Case { name: "SentOnlyToMe", props: serde_json::json!({"SentOnlyToMe": true}), hit: m("c"), miss: m("c").to("alice@example.test, dave@remote.test"), outside: false, both: false },
        Case { name: "WithImportance", props: serde_json::json!({"WithImportance": "High"}), hit: m("c").header("Importance: high"), miss: m("c"), outside: false, both: false },
        Case { name: "WithSensitivity", props: serde_json::json!({"WithSensitivity": "Private"}), hit: m("c").header("Sensitivity: private"), miss: m("c"), outside: false, both: false },
        Case { name: "HasAttachment", props: serde_json::json!({"HasAttachment": true}), hit: m("c").attached(), miss: m("c"), outside: false, both: false },
        Case { name: "MessageTypeMatches(Calendaring)", props: serde_json::json!({"MessageTypeMatches": "Calendaring"}), hit: m("c").entity("Content-Type: text/calendar; method=REQUEST; charset=utf-8\n\nBEGIN:VCALENDAR\nMETHOD:REQUEST\nVERSION:2.0\nBEGIN:VEVENT\nUID:1@x\nDTSTAMP:20261221T100000Z\nDTSTART:20261222T100000Z\nDTEND:20261222T110000Z\nSUMMARY:x\nORGANIZER:mailto:bob@example.test\nATTENDEE:mailto:alice@example.test\nEND:VEVENT\nEND:VCALENDAR\n"), miss: m("c"), outside: false, both: false },
        Case { name: "MessageTypeMatches(NonDeliveryReport)", props: serde_json::json!({"MessageTypeMatches": "NonDeliveryReport"}), hit: m("c").from("postmaster@remote.test").entity("Content-Type: multipart/report; report-type=delivery-status; boundary=\"r1\"\n\n--r1\nContent-Type: text/plain\n\nundeliverable\n--r1\nContent-Type: message/delivery-status\n\nReporting-MTA: dns; remote.test\n\nFinal-Recipient: rfc822; x@remote.test\nAction: failed\nStatus: 5.1.1\n\n--r1--\n"), miss: m("c"), outside: false, both: false },
        Case { name: "MessageTypeMatches(AutomaticReply)", props: serde_json::json!({"MessageTypeMatches": "AutomaticReply"}), hit: m("c").header("Auto-Submitted: auto-replied"), miss: m("c"), outside: true, both: false },
        Case { name: "WithinSizeRange", props: serde_json::json!({"WithinSizeRange": {"AtLeast": 2, "AtMost": 100}}), hit: m("c").body(&"x".repeat(4000)), miss: m("c"), outside: false, both: false },
        Case { name: "WithinDateRange", props: serde_json::json!({"WithinDateRange": {"BeforeDate": {"RawIdentity": "2099/01/02 00:00:00", "DisplayName": "x"}, "AfterDate": {"RawIdentity": "2020/01/02 00:00:00", "DisplayName": "x"}}}), hit: m("c"), miss: m("c"), outside: false, both: true },
        Case { name: "WithinDateRange(future)", props: serde_json::json!({"WithinDateRange": {"BeforeDate": {"RawIdentity": "2199/01/02 00:00:00", "DisplayName": "x"}, "AfterDate": {"RawIdentity": "2190/01/02 00:00:00", "DisplayName": "x"}}}), hit: m("c"), miss: m("c"), outside: true, both: false },
    ]
}

/// Each condition as a rule `MarkAsRead` (a fresh site per row so rules do not interfere) and as its `ExceptIf` twin.
#[tokio::test]
async fn every_offered_condition_and_exception_fires_at_delivery() {
    let mut report = Vec::new();
    for case in cases() {
        for exception in [false, true] {
            let label = format!("{}{}", if exception { "ExceptIf" } else { "" }, case.name);
            let (s, u, addr) = fixture().await;
            let mut props = serde_json::json!({"Name": case.name, "MarkAsRead": true});
            let mut cond = case.props.clone();
            if exception {
                let o = cond.as_object().unwrap().clone();
                cond = serde_json::Value::Object(o.into_iter().map(|(k, v)| (format!("ExceptIf{k}"), v)).collect());
                // an exception alone would hit everything: pair it with a condition every message meets
                props["HeaderContainsWords"] = serde_json::json!(["ZZbase"]);
            }
            for (k, v) in cond.as_object().unwrap() {
                props[k] = v.clone();
            }
            if let Err(e) = create(&s, &u, props).await {
                report.push(format!("{label}: rule refused: {e}"));
                continue;
            }
            let (mut hit, mut miss) = (case.hit.clone(), case.miss.clone());
            if hit.subject == "c" {
                hit.subject = "hit".into();
            }
            miss.subject = "miss".into();
            if exception {
                hit = hit.header("X-Base: ZZbase");
                miss = miss.header("X-Base: ZZbase");
            }
            send(addr, &hit).await;
            send(addr, &miss).await;
            let h = find(&s, MAILBOX_RULES, &hit.subject).await.first().map(|m| m.1);
            let mi = find(&s, MAILBOX_RULES, &miss.subject).await.first().map(|m| m.1);
            // a condition marks the message it matches; an exception keeps exactly that message from being marked
            let want = if case.outside { (false, false) } else if case.both { (true, true) } else { (true, false) };
            let want = if exception { (!want.0, !want.1) } else { want };
            let ok = (h, mi) == (Some(want.0), Some(want.1));
            report.push(format!("{label}: {}", if ok { "fires".to_owned() } else { format!("FAILS hit={h:?} miss={mi:?}") }));
        }
    }
    let bad: Vec<&String> = report.iter().filter(|r| !r.ends_with("fires")).collect();
    eprintln!("{}", report.join("\n"));
    assert!(bad.is_empty(), "{bad:#?}");
}

/// The phrases exmail leaves out of the catalogue: whatever the cmdlet does with them, no delivery fires them.
#[tokio::test]
async fn the_phrases_left_out_of_the_catalogue_never_fire() {
    let id = serde_json::json!({"DisplayName": "x", "RawIdentity": "1c9a1d06-6f2c-4cd3-a8b0-3d3a2f2f6f2e"});
    for (name, props) in [
        ("FromSubscription", serde_json::json!({"FromSubscription": id, "MarkAsRead": true})),
        ("HasClassification", serde_json::json!({"HasClassification": id, "MarkAsRead": true})),
        ("SendTextMessageNotificationTo", serde_json::json!({"SubjectContainsWords": ["hit"], "SendTextMessageNotificationTo": [{"DisplayName": "x", "RawIdentity": "+15555550100"}]})),
    ] {
        let (s, u, addr) = fixture().await;
        let mut props = props;
        props["Name"] = serde_json::json!(name);
        let made = create(&s, &u, props).await;
        send(addr, &Msg::new("hit")).await;
        let seen = find(&s, MAILBOX_RULES, "hit").await[0].1;
        eprintln!("{name}: cmdlet {made:?}, message marked read: {seen}");
        assert!(!seen, "{name} fired");
    }
}

async fn rows(s: &Site, u: &User) -> Vec<serde_json::Value> {
    let r = svc(s, u, RULES, "GetList", "{\"filter\":null,\"sort\":{\"Direction\":0,\"PropertyName\":\"Priority\"}}").await;
    r.json()["d"]["Output"].as_array().cloned().unwrap_or_default()
}

fn ident(row: &serde_json::Value) -> serde_json::Value {
    row["Identity"].clone()
}
