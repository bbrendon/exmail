//! HTTP-level tests: a router with `handle` as fallback, driven with WBXML bodies.

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::{Flags, FolderRole, Store};
use ex_wbxml::{
    Element, decode, encode,
    tags::{
        airsync as a, airsyncbase as ab, calendar as cal, composemail as cm, contacts as co, email as em,
        folderhierarchy as fh, getitemestimate as ge, itemoperations as io, move_ as mv, ping as pg, provision as pr,
        resolverecipients as rr,
        settings as se,
    },
};
use std::sync::Arc;
use tower::ServiceExt;

const MSG: &[u8] = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: Hello there\r\nMessage-ID: <1@example.com>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nBody text\r\n";
const MSG_ATT: &[u8] = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: With attachment\r\nMessage-ID: <2@example.com>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n--b\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\nContent-Disposition: attachment; filename=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8gd29ybGQ=\r\n--b--\r\n";

struct Env {
    _dir: tempfile::TempDir,
    store: Store,
    app: Router,
    ews: Router,
    bob: i64,
    alice: i64,
    state: AppState,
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
        // the operator's Exchange files, when present: the quarantine mail reads its texts from them
        ecp: ex_core::config::Ecp { client_dir: Some("/srv/exchange/exchange-install/V15/ClientAccess/ecp".into()).filter(|p: &std::path::PathBuf| p.is_dir()) },
        oidc: None,
        kerberos: None,
        webmail: Default::default(),
        logging: Default::default(),
        activesync: Default::default(),
        eas_client_cert: Default::default(),
    };
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    let ews_state = state.clone();
    let kept_state = state.clone();
    let app = Router::new().fallback(move |req: axum::extract::Request| {
        let state = state.clone();
        async move { ex_eas::handle(state, req).await }
    });
    let ews = Router::new().fallback(move |req: axum::extract::Request| {
        let state = ews_state.clone();
        async move { ex_ews::handle(state, req).await }
    });
    Env { _dir: dir, store, app, ews, bob: bob.id, alice: alice.id, state: kept_state }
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

// ---------------------------------------------------------------------- HTTP layer

#[tokio::test]
async fn options_returns_exchange_headers() {
    let e = env().await;
    let req = Request::builder()
        .method("OPTIONS")
        .uri("/Microsoft-Server-ActiveSync")
        .header(header::AUTHORIZATION, basic("bob@example.com"))
        .body(Body::empty())
        .unwrap();
    let r = e.send(req).await;
    assert_eq!(r.status, StatusCode::OK);
    let h = |n: &str| r.headers.get(n).unwrap().to_str().unwrap().to_owned();
    assert_eq!(h("MS-Server-ActiveSync"), "15.2");
    assert_eq!(h("MS-ASProtocolVersions"), "2.0,2.1,2.5,12.0,12.1,14.0,14.1,16.0,16.1");
    assert!(h("MS-ASProtocolCommands").starts_with("Sync,SendMail,SmartForward,SmartReply,GetAttachment"));
    assert!(h("MS-ASProtocolCommands").ends_with("ValidateCert,Find"));
    assert_eq!(h("Public"), "OPTIONS,POST");
    assert_eq!(h("Allow"), "OPTIONS,POST");
    // Live capture: the empty OPTIONS reply is typed as WBXML and private.
    assert_eq!(h("Content-Type"), "application/vnd.ms-sync.wbxml");
    assert_eq!(h("Cache-Control"), "private");
    assert!(r.body.is_empty());
    assert!(r.headers.get("X-MS-RP").is_none());
    assert!(r.headers.get("MS-ASSeamlessUpgradeVersions").is_none());

    // 12.0 asks for the seamless upgrade header.
    let req = Request::builder()
        .method("OPTIONS")
        .uri("/microsoft-server-activesync")
        .header(header::AUTHORIZATION, basic("bob@example.com"))
        .header("MS-ASProtocolVersion", "12.0")
        .body(Body::empty())
        .unwrap();
    assert_eq!(e.send(req).await.headers.get("MS-ASSeamlessUpgradeVersions").unwrap(), "12.1");

    // Without credentials: 401 with a Basic challenge.
    let req = Request::builder().method("OPTIONS").uri("/Microsoft-Server-ActiveSync").body(Body::empty()).unwrap();
    let r = e.send(req).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.headers.contains_key(header::WWW_AUTHENTICATE));
}

/// Exchange setup enables IIS dynamic compression for every MIME type; the lab gzips its successful ActiveSync
/// answers (analysis/live/activesync-live.txt) and leaves its own error pages uncompressed.
#[tokio::test]
async fn successful_answers_are_gzipped_when_the_client_accepts_it() {
    use std::io::Read;
    let e = env().await;
    let body = encode(&foldersync("0"));
    let call = |accept: Option<&'static str>| {
        let mut b = Request::builder()
            .method("POST")
            .uri("/Microsoft-Server-ActiveSync?Cmd=FolderSync&User=bob@example.com&DeviceId=DEV1&DeviceType=iPhone")
            .header(header::AUTHORIZATION, basic("bob@example.com"))
            .header("MS-ASProtocolVersion", "14.1")
            .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml");
        if let Some(a) = accept {
            b = b.header(header::ACCEPT_ENCODING, a);
        }
        b.body(Body::from(body.clone())).unwrap()
    };
    let r = e.send(call(Some("gzip, deflate"))).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()), Some("gzip"));
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(&r.body[..]).read_to_end(&mut plain).unwrap();
    assert_eq!(decode(&plain).unwrap().text_of(fh::STATUS), Some("1"));
    // No Accept-Encoding, or gzip refused with q=0: the answer is sent as is.
    for accept in [None, Some("gzip;q=0")] {
        let r = e.send(call(accept)).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(!r.headers.contains_key(header::CONTENT_ENCODING), "{accept:?}");
        assert_eq!(decode(&r.body).unwrap().text_of(fh::STATUS), Some("1"));
    }
}

/// A request over the virtual directory's `maxRequestLength` (10240 KB) is answered as `SendMail` status 115, whatever
/// the command (lab); 10 MiB itself is taken.
#[tokio::test]
async fn a_request_over_the_maximum_length_is_refused() {
    let e = env().await;
    let request = |len: usize| {
        // Trailing bytes after the WBXML document are ignored, so this is a valid FolderSync of `len` bytes.
        let mut data = encode(&foldersync("0"));
        data.resize(len, 0);
        Request::builder()
            .method("POST")
            .uri("/Microsoft-Server-ActiveSync?Cmd=FolderSync&User=bob@example.com&DeviceId=DEV1&DeviceType=iPhone")
            .header(header::AUTHORIZATION, basic("bob@example.com"))
            .header("MS-ASProtocolVersion", "14.1")
            .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml")
            .body(Body::from(data))
            .unwrap()
    };
    let r = e.send(request(10_240 * 1024)).await;
    assert_eq!((r.status, r.xml().text_of(fh::STATUS)), (StatusCode::OK, Some("1")));
    let r = e.send(request(10_240 * 1024 + 1)).await;
    assert_eq!(r.status, StatusCode::OK);
    let x = r.xml();
    assert_eq!((x.tag, x.text_of(cm::STATUS)), (cm::SEND_MAIL, Some("115")));
}

#[tokio::test]
async fn post_validation_status_codes() {
    let e = env().await;
    let body = foldersync("0");
    // No protocol version header -> 505.
    let mut req = Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV1", Some(&body));
    req.headers_mut().remove("MS-ASProtocolVersion");
    assert_eq!(e.send(req).await.status, StatusCode::HTTP_VERSION_NOT_SUPPORTED);
    // Unsupported versions -> 400 (2.5 is known to Exchange but not implemented here).
    for v in ["2.5", "99.0", "16.2", "14", "abc"] {
        assert_eq!(e.cmd_v(v, "FolderSync", &body).await.status, StatusCode::BAD_REQUEST, "version {v}");
    }
    // Unknown command -> 501.
    assert_eq!(e.cmd("Frobnicate", &body).await.status, StatusCode::NOT_IMPLEMENTED);
    // Bad device id / type: HTTP 200 with the command's own status 108 / 109 from 14.0 on, a bare 400 before.
    let bad_id = |version: &str, cmd: &str, query: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/Microsoft-Server-ActiveSync?Cmd={cmd}&{query}"))
            .header(header::AUTHORIZATION, basic("bob@example.com"))
            .header("MS-ASProtocolVersion", version)
            .body(Body::empty())
            .unwrap()
    };
    let r = e.send(bad_id("14.1", "FolderSync", "DeviceId=bad-id&DeviceType=iPhone")).await;
    assert_eq!(r.xml().text_of(fh::STATUS), Some("108"));
    let r = e.send(bad_id("14.1", "Sync", "DeviceId=DEV1&DeviceType=bad-type")).await.xml();
    assert_eq!((r.tag, r.text_of(a::STATUS)), (a::SYNC, Some("109")));
    let r = e.send(bad_id("12.1", "FolderSync", "DeviceId=bad-id&DeviceType=iPhone")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.is_empty());
    // GetAttachment has no XML root, so its errors are always bare.
    let r = e.send(bad_id("12.1", "GetAttachment", "DeviceType=iPhone")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // A body in another content type (or none) has no root: FolderSync/Status 101 from 14.0, 400 before.
    let junk = |version: &str, ctype: Option<&str>| {
        let mut b = Request::builder()
            .method("POST")
            .uri("/Microsoft-Server-ActiveSync?Cmd=FolderSync&DeviceId=DEV1&DeviceType=iPhone")
            .header(header::AUTHORIZATION, basic("bob@example.com"))
            .header("MS-ASProtocolVersion", version)
            .header(header::CONTENT_LENGTH, "4");
        if let Some(c) = ctype {
            b = b.header(header::CONTENT_TYPE, c);
        }
        b.body(Body::from("abcd")).unwrap()
    };
    assert_eq!(e.send(junk("14.1", None)).await.xml().text_of(fh::STATUS), Some("101"));
    assert_eq!(e.send(junk("14.1", Some("text/xml"))).await.xml().text_of(fh::STATUS), Some("101"));
    assert_eq!(e.send(junk("12.1", None)).await.status, StatusCode::BAD_REQUEST);
    // Garbage WBXML is Status 102 from 14.0 on, for every command with a root.
    let garbage = |cmd: &str, version: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/Microsoft-Server-ActiveSync?Cmd={cmd}&DeviceId=DEV1&DeviceType=iPhone"))
            .header(header::AUTHORIZATION, basic("bob@example.com"))
            .header("MS-ASProtocolVersion", version)
            .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml")
            .body(Body::from(vec![3u8, 1, 0x6a, 0, 0x45, 0xff]))
            .unwrap()
    };
    assert_eq!(e.send(garbage("FolderSync", "14.1")).await.xml().text_of(fh::STATUS), Some("102"));
    assert_eq!(e.send(garbage("Sync", "16.1")).await.xml().text_of(a::STATUS), Some("102"));
    assert_eq!(e.send(garbage("Sync", "12.1")).await.status, StatusCode::BAD_REQUEST);
    // No DeviceId at all.
    let req = Request::builder()
        .method("POST")
        .uri("/Microsoft-Server-ActiveSync?Cmd=FolderSync&DeviceType=iPhone")
        .header(header::AUTHORIZATION, basic("bob@example.com"))
        .header("MS-ASProtocolVersion", "14.1")
        .body(Body::empty())
        .unwrap();
    assert_eq!(e.send(req).await.xml().text_of(fh::STATUS), Some("108"));
    // An empty request body: Status 101 as well (no root element).
    let r = e.send(Env::post_req("bob@example.com", "Provision", "14.1", "DEV1", None)).await.xml();
    assert_eq!(r.text_of(pr::STATUS), Some("101"));
    // Another root: the command's own validation status.
    assert_eq!(e.cmd("Provision", &foldersync("0")).await.xml().text_of(pr::STATUS), Some("2"));
    assert_eq!(e.cmd("Ping", &foldersync("0")).await.xml().text_of(pg::STATUS), Some("4"));
    assert_eq!(e.cmd("Settings", &foldersync("0")).await.xml().text_of(se::STATUS), Some("2"));
    assert_eq!(e.cmd("ItemOperations", &foldersync("0")).await.xml().text_of(io::STATUS), Some("2"));
    assert_eq!(e.cmd("ResolveRecipients", &foldersync("0")).await.xml().text_of(rr::STATUS), Some("5"));
    let r = e.cmd("MoveItems", &foldersync("0")).await.xml();
    assert_eq!(r.path(&[mv::RESPONSE, mv::STATUS]).and_then(|s| s.as_str()), Some("5"));
    let r = e.cmd("GetItemEstimate", &foldersync("0")).await.xml();
    assert_eq!(r.path(&[ge::RESPONSE, ge::STATUS]).and_then(|s| s.as_str()), Some("103"));
    let r = e.cmd_v("12.1", "GetItemEstimate", &foldersync("0")).await.xml();
    assert_eq!(r.path(&[ge::RESPONSE, ge::STATUS]).and_then(|s| s.as_str()), Some("2"));
    let empty = e.cmd("FolderSync", &Element::new(fh::FOLDER_SYNC)).await.xml();
    assert_eq!(empty.text_of(fh::STATUS), Some("10"));
    let bad_key = e.cmd("FolderSync", &foldersync("x")).await.xml();
    assert_eq!(bad_key.text_of(fh::STATUS), Some("9"));
    // A GET runs the POST pipeline (lab): without a protocol version it is 505, with one it fails as no command, 501.
    let req = Request::builder().method("GET").uri("/Microsoft-Server-ActiveSync").header(header::AUTHORIZATION, basic("bob@example.com")).body(Body::empty()).unwrap();
    assert_eq!(e.send(req).await.status, StatusCode::HTTP_VERSION_NOT_SUPPORTED);
    let req = Request::builder()
        .method("GET")
        .uri("/Microsoft-Server-ActiveSync?Cmd=FolderSync&User=bob&DeviceId=GETPROBE&DeviceType=iPhone")
        .header(header::AUTHORIZATION, basic("bob@example.com"))
        .header("MS-ASProtocolVersion", "14.1")
        .body(Body::empty())
        .unwrap();
    assert_eq!(e.send(req).await.status, StatusCode::NOT_IMPLEMENTED);
    // Responses carry the WBXML content type; a hierarchy sync from key 0 also advertises versions/commands.
    let r = e.cmd("FolderSync", &body).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers.get(header::CONTENT_TYPE).unwrap(), "application/vnd.ms-sync.wbxml");
    assert!(r.headers.contains_key("X-MS-RP") && r.headers.contains_key("MS-ASProtocolVersions") && r.headers.contains_key("MS-ASProtocolCommands"));
    assert!(!r.headers.contains_key("MS-Server-ActiveSync"));
    let key = r.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let r = e.cmd("FolderSync", &foldersync(&key)).await;
    assert!(!r.headers.contains_key("X-MS-RP") && !r.headers.contains_key("MS-ASProtocolVersions"));
    // Bare errors carry no advertisement headers either.
    let mut req = Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV1", Some(&body));
    req.headers_mut().remove("MS-ASProtocolVersion");
    let r = e.send(req).await;
    assert_eq!(r.status, StatusCode::HTTP_VERSION_NOT_SUPPORTED);
    assert!(!r.headers.contains_key("X-MS-RP") && !r.headers.contains_key("MS-ASProtocolVersions"));
}

#[tokio::test]
async fn base64_query_form() {
    let e = env().await;
    // version 14.1, FolderSync (9), locale, device "DEV9", no policy key, type "iPhone"
    let mut q = vec![141u8, 9, 0x09, 0x04, 4];
    q.extend_from_slice(b"DEV9");
    q.push(0);
    q.push(6);
    q.extend_from_slice(b"iPhone");
    let enc = base64::engine::general_purpose::STANDARD.encode(q);
    let req = Request::builder()
        .method("POST")
        .uri(format!("/Microsoft-Server-ActiveSync?{enc}"))
        .header(header::AUTHORIZATION, basic("bob@example.com"))
        .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml")
        .body(Body::from(encode(&foldersync("0"))))
        .unwrap();
    let r = e.send(req).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    assert!(folder_map(&r).contains_key("Inbox"));
}

// ---------------------------------------------------------------------- Provision / Settings

#[tokio::test]
async fn provision_two_phase_handshake() {
    let e = env().await;
    let phase1 = Element::new(pr::PROVISION)
        .with(Element::new(se::DEVICE_INFORMATION).with(Element::new(se::SET).with(t(se::MODEL, "iPhone 15")).with(t(se::OS, "iOS 17"))))
        .with(Element::new(pr::POLICIES).with(Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML"))));
    let r = e.cmd("Provision", &phase1).await.xml();
    assert_eq!(r.path(&[se::DEVICE_INFORMATION, se::STATUS]).and_then(|s| s.as_str()), Some("1"));
    assert_eq!(r.text_of(pr::STATUS), Some("1"));
    let policy = r.path(&[pr::POLICIES, pr::POLICY]).unwrap();
    assert_eq!(policy.text_of(pr::STATUS), Some("1"));
    let key = policy.text_of(pr::POLICY_KEY).unwrap().to_owned();
    assert!(key.parse::<u32>().unwrap() != 0);
    let doc = policy.find(pr::DATA).unwrap().find(pr::EAS_PROVISIONINGDOC).unwrap();
    assert_eq!(doc.text_of(pr::DEVICE_PASSWORD_ENABLED), Some("0"));

    // Wrong key is rejected, the right one yields the final key.
    let ack = |k: &str| {
        Element::new(pr::PROVISION).with(
            Element::new(pr::POLICIES).with(Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML")).with(t(pr::POLICY_KEY, k)).with(t(pr::STATUS, 1))),
        )
    };
    let bad = e.cmd("Provision", &ack("12345")).await.xml();
    assert_eq!(bad.path(&[pr::POLICIES, pr::POLICY, pr::STATUS]).and_then(|s| s.as_str()), Some("5"));
    let ok = e.cmd("Provision", &ack(&key)).await.xml();
    let fin = ok.path(&[pr::POLICIES, pr::POLICY]).unwrap();
    assert_eq!(fin.text_of(pr::STATUS), Some("1"));
    assert_ne!(fin.text_of(pr::POLICY_KEY).unwrap(), "0");
    // The key to acknowledge stays valid (Exchange keeps PolicyKeyWaitingAck): acknowledging again yields the
    // same final key, and asking for the policy again hands out the same key to acknowledge.
    let again = e.cmd("Provision", &ack(&key)).await.xml();
    assert_eq!(again.path(&[pr::POLICIES, pr::POLICY, pr::POLICY_KEY]).and_then(|k| k.as_str()), fin.text_of(pr::POLICY_KEY));
    let phase1_again = e.cmd("Provision", &phase1).await.xml();
    assert_eq!(phase1_again.path(&[pr::POLICIES, pr::POLICY, pr::POLICY_KEY]).and_then(|k| k.as_str()), Some(key.as_str()));
    // The final key is not the key to acknowledge, and the final key cannot be acknowledged.
    assert_ne!(fin.text_of(pr::POLICY_KEY), Some(key.as_str()));
    let nope = e.cmd("Provision", &ack(fin.text_of(pr::POLICY_KEY).unwrap())).await.xml();
    assert_eq!(nope.path(&[pr::POLICIES, pr::POLICY, pr::STATUS]).and_then(|s| s.as_str()), Some("5"));
    // Without policies the request is plain success; an unknown acknowledgement status is a protocol error;
    // 12.x has no DeviceInformation in Provision.
    assert_eq!(e.cmd("Provision", &Element::new(pr::PROVISION)).await.xml().text_of(pr::STATUS), Some("1"));
    let bad_status = Element::new(pr::PROVISION).with(Element::new(pr::POLICIES).with(
        Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML")).with(t(pr::POLICY_KEY, &key)).with(t(pr::STATUS, 9)),
    ));
    assert_eq!(e.cmd("Provision", &bad_status).await.xml().text_of(pr::STATUS), Some("2"));
    let r = e.send(Env::post_req("bob@example.com", "Provision", "12.1", "DEV1", Some(&phase1))).await.xml();
    assert_eq!(r.text_of(pr::STATUS), Some("2"));

    // The default policy allows non-provisionable devices: no key header is fine. A key the device was
    // not given is DeviceNotProvisioned (142, never provisioned) or InvalidPolicyKey (144), in the body
    // from 14.0 and as a bare 449 before.
    let with_key = |v: &str, dev: &str, k: &str| {
        let mut req = Env::post_req("bob@example.com", "FolderSync", v, dev, Some(&foldersync("0")));
        req.headers_mut().insert("X-MS-PolicyKey", k.parse().unwrap());
        req
    };
    assert_eq!(e.send(with_key("14.1", "DEV1", "999")).await.xml().text_of(fh::STATUS), Some("144"));
    assert_eq!(e.send(with_key("14.1", "DEV1", "0")).await.xml().text_of(fh::STATUS), Some("144"));
    assert_eq!(e.send(with_key("14.1", "NEVER", "999")).await.xml().text_of(fh::STATUS), Some("142"));
    let r = e.send(with_key("12.1", "NEVER", "999")).await;
    assert_eq!((r.status.as_u16(), r.body.is_empty()), (449, true));
    let final_key = fin.text_of(pr::POLICY_KEY).unwrap().to_owned();
    assert_eq!(e.send(with_key("14.1", "DEV1", &final_key)).await.xml().text_of(fh::STATUS), Some("1"));
    // Provision itself (and Ping) is never refused for its key.
    let mut req = Env::post_req("bob@example.com", "Provision", "14.1", "NEVER", Some(&Element::new(pr::PROVISION)));
    req.headers_mut().insert("X-MS-PolicyKey", "999".parse().unwrap());
    assert_eq!(e.send(req).await.xml().tag, pr::PROVISION);
    // Unknown policy type.
    let odd = Element::new(pr::PROVISION).with(Element::new(pr::POLICIES).with(Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "Nope"))));
    let r = e.cmd("Provision", &odd).await.xml();
    // Live capture: 14.1+ phase one without DeviceInformation is status 165 (DeviceInformationRequired).
    assert_eq!(r.text_of(pr::STATUS), Some("165"));
}

#[tokio::test]
async fn settings_user_information_oof_and_device_information() {
    let e = env().await;
    let req = Element::new(se::SETTINGS)
        .with(Element::new(se::OOF).with(Element::new(se::GET).with(t(se::BODY_TYPE, "TEXT"))))
        .with(Element::new(se::USER_INFORMATION).with(Element::new(se::GET)))
        .with(Element::new(se::DEVICE_INFORMATION).with(Element::new(se::SET).with(t(se::MODEL, "Pixel"))));
    let r = e.cmd("Settings", &req).await.xml();
    assert_eq!(r.text_of(se::STATUS), Some("1"));
    let oof = r.find(se::OOF).unwrap();
    assert_eq!(oof.text_of(se::STATUS), Some("1"));
    assert_eq!(oof.find(se::GET).unwrap().text_of(se::OOF_STATE), Some("0"));
    let get = r.find(se::USER_INFORMATION).unwrap().find(se::GET).unwrap();
    let emails = get.find(se::ACCOUNTS).unwrap().find(se::ACCOUNT).unwrap().find(se::EMAIL_ADDRESSES).unwrap();
    assert_eq!(emails.text_of(se::PRIMARY_SMTP_ADDRESS), Some("bob@example.com"));
    // From 14.1 the primary address is only PrimarySmtpAddress; the others are SmtpAddress.
    let smtp: Vec<_> = emails.find_all(se::SMTP_ADDRESS).filter_map(|x| x.as_str()).collect();
    assert_eq!(smtp, vec!["robert@example.com"]);
    assert_eq!(r.find(se::DEVICE_INFORMATION).unwrap().text_of(se::STATUS), Some("1"));
    // Before 14.1 every address is a plain SmtpAddress and there is no Accounts level.
    let old = Env::post_req("bob@example.com", "Settings", "14.0", "DEV1", Some(&Element::new(se::SETTINGS).with(Element::new(se::USER_INFORMATION).with(Element::new(se::GET)))));
    let r = e.send(old).await.xml();
    let emails = r.find(se::USER_INFORMATION).unwrap().find(se::GET).unwrap().find(se::EMAIL_ADDRESSES).unwrap();
    let smtp: Vec<_> = emails.find_all(se::SMTP_ADDRESS).filter_map(|x| x.as_str()).collect();
    assert_eq!(smtp, vec!["bob@example.com", "robert@example.com"]);
    assert!(!emails.has(se::PRIMARY_SMTP_ADDRESS));
    // DevicePassword: recovery is disabled by the default policy, so a password is DeniedByPolicy.
    let dp = |p: &str| Element::new(se::SETTINGS).with(Element::new(se::DEVICE_PASSWORD).with(Element::new(se::SET).with(t(se::PASSWORD, p))));
    let status = |r: Element| r.find(se::DEVICE_PASSWORD).and_then(|d| d.text_of(se::STATUS)).map(str::to_owned);
    assert_eq!(status(e.cmd("Settings", &dp("secret")).await.xml()).as_deref(), Some("7"));
    assert_eq!(status(e.cmd("Settings", &dp("")).await.xml()).as_deref(), Some("1"));
    assert_eq!(status(e.cmd("Settings", &dp(&"x".repeat(256))).await.xml()).as_deref(), Some("5"));
    // IRM is not enabled: status 168 and an empty template list.
    let rms = Element::new(se::SETTINGS).with(Element::new(se::RIGHTS_MANAGEMENT_INFORMATION).with(Element::new(se::GET)));
    let r = e.cmd("Settings", &rms).await.xml();
    let rm = r.find(se::RIGHTS_MANAGEMENT_INFORMATION).unwrap();
    assert_eq!(rm.text_of(se::STATUS), Some("168"));
    assert!(rm.find(se::GET).unwrap().has(ex_wbxml::tags::rightsmanagement::RIGHTS_MANAGEMENT_TEMPLATES));
    // Oof without Get or Set fails the schema: the whole command is status 2.
    let r = e.cmd("Settings", &Element::new(se::SETTINGS).with(Element::new(se::OOF))).await.xml();
    assert_eq!((r.text_of(se::STATUS), r.has(se::OOF)), (Some("2"), false));

    // 14.0-style response carries EmailAddresses directly under Get; Oof Set is remembered.
    let set = Element::new(se::SETTINGS)
        .with(Element::new(se::OOF).with(Element::new(se::SET).with(t(se::OOF_STATE, 1)).with(
            Element::new(se::OOF_MESSAGE).with(Element::new(se::APPLIES_TO_INTERNAL)).with(t(se::ENABLED, 1)).with(t(se::REPLY_MESSAGE, "Away")).with(t(se::BODY_TYPE, "HTML")),
        )))
        .with(Element::new(se::USER_INFORMATION).with(Element::new(se::GET)));
    let r = e.cmd_v("14.0", "Settings", &set).await.xml();
    assert!(r.find(se::USER_INFORMATION).unwrap().find(se::GET).unwrap().has(se::EMAIL_ADDRESSES));
    let r = e.cmd("Settings", &Element::new(se::SETTINGS).with(Element::new(se::OOF).with(Element::new(se::GET).with(t(se::BODY_TYPE, "HTML"))))).await.xml();
    let get = r.find(se::OOF).unwrap().find(se::GET).unwrap();
    assert_eq!(get.text_of(se::OOF_STATE), Some("1"));
    assert_eq!(get.find(se::OOF_MESSAGE).unwrap().text_of(se::REPLY_MESSAGE), Some("Away"));
}

// ---------------------------------------------------------------------- FolderSync

#[tokio::test]
async fn foldersync_initial_incremental_and_keys() {
    let e = env().await;
    let r = e.cmd("FolderSync", &foldersync("0")).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    let key1 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    assert_ne!(key1, "0");
    let changes = r.find(fh::CHANGES).unwrap();
    let adds: Vec<&Element> = changes.find_all(fh::ADD).collect();
    assert_eq!(changes.text_of(fh::COUNT), Some(adds.len().to_string().as_str()));
    let by_name = folder_map(&r);
    for (name, ty) in [("Inbox", "2"), ("Drafts", "3"), ("Deleted Items", "4"), ("Sent Items", "5"), ("Outbox", "6"), ("Tasks", "7"), ("Calendar", "8"), ("Contacts", "9"), ("Notes", "10"), ("Junk Email", "12")] {
        let f = adds.iter().find(|f| f.text_of(fh::DISPLAY_NAME) == Some(name)).unwrap_or_else(|| panic!("{name} missing"));
        assert_eq!(f.text_of(fh::TYPE), Some(ty), "{name}");
        assert_eq!(f.text_of(fh::PARENT_ID), Some("0"), "{name}");
    }
    assert!(!by_name.contains_key("Root") && !by_name.contains_key("Top of Information Store"));

    // Nothing changed: same key, no changes.
    let r = e.cmd("FolderSync", &foldersync(&key1)).await.xml();
    assert_eq!(r.text_of(fh::SYNC_KEY), Some(key1.as_str()));
    assert_eq!(r.find(fh::CHANGES).unwrap().text_of(fh::COUNT), Some("0"));

    // A folder created in the store arrives as Add under the right parent, then Update, then Delete.
    let top = e.store.folder_by_role(e.bob, FolderRole::MsgFolderRoot).await.unwrap();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let f = e.store.create_folder(e.bob, inbox.id, "Projects", "IPF.Note").await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key1)).await.xml();
    let key2 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    assert_ne!(key2, key1);
    let add = r.find(fh::CHANGES).unwrap().find(fh::ADD).unwrap();
    assert_eq!(add.text_of(fh::DISPLAY_NAME), Some("Projects"));
    assert_eq!(add.text_of(fh::PARENT_ID), Some(by_name["Inbox"].as_str()));
    assert_eq!(add.text_of(fh::TYPE), Some("12"));
    let projects_id = add.text_of(fh::SERVER_ID).unwrap().to_owned();

    // Replaying the previous key yields the same change again.
    let r = e.cmd("FolderSync", &foldersync(&key1)).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    assert_eq!(r.find(fh::CHANGES).unwrap().find(fh::ADD).unwrap().text_of(fh::SERVER_ID), Some(projects_id.as_str()));
    let key3 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();

    e.store.update_folder(e.bob, f.id, Some("Projects 2027"), Some(top.id)).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key3)).await.xml();
    let key4 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let upd = r.find(fh::CHANGES).unwrap().find(fh::UPDATE).unwrap();
    assert_eq!(upd.text_of(fh::SERVER_ID), Some(projects_id.as_str()));
    assert_eq!(upd.text_of(fh::DISPLAY_NAME), Some("Projects 2027"));
    assert_eq!(upd.text_of(fh::PARENT_ID), Some("0"));

    e.store.delete_folder(e.bob, f.id).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key4)).await.xml();
    let del = r.find(fh::CHANGES).unwrap().find(fh::DELETE).unwrap();
    assert_eq!(del.text_of(fh::SERVER_ID), Some(projects_id.as_str()));

    // Bad key -> status 9; malformed -> 10.
    assert_eq!(e.cmd("FolderSync", &foldersync("424242")).await.xml().text_of(fh::STATUS), Some("9"));
    assert_eq!(e.cmd("FolderSync", &Element::new(fh::FOLDER_SYNC)).await.xml().text_of(fh::STATUS), Some("10"));
    // Another device has its own ids and keys.
    let other = e.send(Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV2", Some(&foldersync("0")))).await.xml();
    let first = other.find(fh::CHANGES).unwrap().find(fh::ADD).unwrap();
    assert_eq!(first.text_of(fh::SERVER_ID), Some("1"), "short ids are per device");
}

/// Hierarchy changes come in the store's deep hierarchy table order (depth first, siblings by name ignoring
/// case, accents only as a tie-break), so a parent precedes its children even when it was created later.
/// Short ids are handed out in that order.
#[tokio::test]
async fn foldersync_lists_folders_depth_first_by_name() {
    let e = env().await;
    let top = e.store.folder_by_role(e.bob, FolderRole::MsgFolderRoot).await.unwrap();
    let child = e.store.create_folder(e.bob, top.id, "zz child", "IPF.Note").await.unwrap();
    let parent = e.store.create_folder(e.bob, top.id, "Mid", "IPF.Note").await.unwrap();
    e.store.update_folder(e.bob, child.id, None, Some(parent.id)).await.unwrap();
    e.store.create_folder(e.bob, top.id, "\u{c9}tude", "IPF.Note").await.unwrap();
    e.store.create_folder(e.bob, top.id, "etude", "IPF.Note").await.unwrap();
    e.store.create_folder(e.bob, top.id, "apple", "IPF.Note").await.unwrap();

    let r = e.cmd("FolderSync", &foldersync("0")).await.xml();
    let adds: Vec<&Element> = r.find(fh::CHANGES).unwrap().find_all(fh::ADD).collect();
    let names: Vec<&str> = adds.iter().map(|a| a.text_of(fh::DISPLAY_NAME).unwrap()).filter(|n| *n != "RecipientInfo").collect();
    let mut expected = names.clone();
    expected.sort_by_key(|n| n.to_lowercase().replace('\u{e9}', "e"));
    // "zz child" is under "Mid", right after it; everything else is a top-level folder in name order.
    expected.retain(|n| *n != "zz child");
    let mid = expected.iter().position(|n| *n == "Mid").unwrap();
    expected.insert(mid + 1, "zz child");
    assert_eq!(names, expected);
    assert!(names.iter().position(|n| *n == "etude").unwrap() < names.iter().position(|n| *n == "\u{c9}tude").unwrap(), "accent breaks the tie");
    let ids: Vec<&str> = adds.iter().map(|a| a.text_of(fh::SERVER_ID).unwrap()).filter(|i| *i != "RI").collect();
    assert_eq!(ids, (1..=ids.len()).map(|n| n.to_string()).collect::<Vec<_>>(), "short ids follow the order");
    let mid_id = adds.iter().find(|a| a.text_of(fh::DISPLAY_NAME) == Some("Mid")).unwrap().text_of(fh::SERVER_ID).unwrap();
    let child_add = adds.iter().find(|a| a.text_of(fh::DISPLAY_NAME) == Some("zz child")).unwrap();
    assert_eq!(child_add.text_of(fh::PARENT_ID), Some(mid_id));
}

#[tokio::test]
async fn folder_create_update_delete() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let key = e.cmd("FolderSync", &foldersync("0")).await.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let create = |k: &str, name: &str, parent: &str| {
        Element::new(fh::FOLDER_CREATE).with(t(fh::SYNC_KEY, k)).with(t(fh::PARENT_ID, parent)).with(t(fh::DISPLAY_NAME, name)).with(t(fh::TYPE, 12))
    };
    let r = e.cmd("FolderCreate", &create(&key, "Receipts", &ids["Inbox"])).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    let sid = r.text_of(fh::SERVER_ID).unwrap().to_owned();
    let key2 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    assert_ne!(key2, key);
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    assert!(e.store.folders(e.bob).await.unwrap().iter().any(|f| f.display_name == "Receipts" && f.parent_id == Some(inbox.id)));
    // The client's own creation is not echoed back.
    let r = e.cmd("FolderSync", &foldersync(&key2)).await.xml();
    assert_eq!(r.find(fh::CHANGES).unwrap().text_of(fh::COUNT), Some("0"));
    // Duplicate name -> 2; stale key -> 9; unknown parent -> 5.
    assert_eq!(e.cmd("FolderCreate", &create(&key2, "Receipts", &ids["Inbox"])).await.xml().text_of(fh::STATUS), Some("2"));
    assert_eq!(e.cmd("FolderCreate", &create("77777", "X", "0")).await.xml().text_of(fh::STATUS), Some("9"));
    assert_eq!(e.cmd("FolderCreate", &create(&key2, "X", "999")).await.xml().text_of(fh::STATUS), Some("5"));

    let upd = Element::new(fh::FOLDER_UPDATE).with(t(fh::SYNC_KEY, &key2)).with(t(fh::SERVER_ID, &sid)).with(t(fh::PARENT_ID, "0")).with(t(fh::DISPLAY_NAME, "Bills"));
    let r = e.cmd("FolderUpdate", &upd).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    let key3 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let top = e.store.folder_by_role(e.bob, FolderRole::MsgFolderRoot).await.unwrap();
    assert!(e.store.folders(e.bob).await.unwrap().iter().any(|f| f.display_name == "Bills" && f.parent_id == Some(top.id)));

    // System folders cannot be deleted (3); unknown ids are 4.
    let del = |k: &str, id: &str| Element::new(fh::FOLDER_DELETE).with(t(fh::SYNC_KEY, k)).with(t(fh::SERVER_ID, id));
    assert_eq!(e.cmd("FolderDelete", &del(&key3, &ids["Inbox"])).await.xml().text_of(fh::STATUS), Some("3"));
    assert_eq!(e.cmd("FolderDelete", &del(&key3, "4242")).await.xml().text_of(fh::STATUS), Some("4"));
    let r = e.cmd("FolderDelete", &del(&key3, &sid)).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    assert!(!e.store.folders(e.bob).await.unwrap().iter().any(|f| f.display_name == "Bills"));
}

/// Outlook for iOS sends FolderCreate "Archive" (type 12, parent 0) until it succeeds. A vanilla Exchange mailbox has no
/// Archive folder (DefaultFoldersCatalog: CanCreate | AlwaysDeferInitialization), so the create succeeds and the folder
/// shows up in later FolderSyncs; ours is a hidden placeholder that the create reveals.
#[tokio::test]
async fn folder_create_archive_reveals_placeholder() {
    let e = env().await;
    let r = e.cmd("FolderSync", &foldersync("0")).await.xml();
    assert!(!r.find(fh::CHANGES).unwrap().find_all(fh::ADD).any(|a| a.text_of(fh::DISPLAY_NAME) == Some("Archive")));
    let key = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let create = |k: &str| {
        Element::new(fh::FOLDER_CREATE).with(t(fh::SYNC_KEY, k)).with(t(fh::PARENT_ID, "0")).with(t(fh::DISPLAY_NAME, "Archive")).with(t(fh::TYPE, 12))
    };
    let r = e.cmd("FolderCreate", &create(&key)).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    assert!(r.text_of(fh::SERVER_ID).is_some());
    let key2 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    assert_ne!(key2, key);
    let arch = e.store.folder_by_role(e.bob, FolderRole::Archive).await.unwrap();
    assert!(!arch.hidden);
    // The second attempt is a real duplicate.
    assert_eq!(e.cmd("FolderCreate", &create(&key2)).await.xml().text_of(fh::STATUS), Some("2"));
    // A fresh device sees the folder.
    let other = e.send(Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV3", Some(&foldersync("0")))).await.xml();
    assert!(other.find(fh::CHANGES).unwrap().find_all(fh::ADD).any(|a| a.text_of(fh::DISPLAY_NAME) == Some("Archive")));
}

// ---------------------------------------------------------------------- Sync (email)

#[tokio::test]
async fn sync_initial_then_items_and_server_changes() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let m1 = e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::SEEN, &[], None).await.unwrap();

    // SyncKey 0: only a new key, no items.
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![body_opts()])])).await.xml();
    let c = first_coll(&r);
    assert_eq!(c.text_of(a::STATUS), Some("1"));
    assert_eq!(c.text_of(a::COLLECTION_ID), Some(inbox_id.as_str()));
    assert!(!c.has(a::COMMANDS));
    let key = key_of(c);
    assert_ne!(key, "0");

    // Next sync delivers both messages as Add with ServerId <collection>:<n>, newest delivery first (Exchange's
    // first walk sorts by ReceivedTime descending).
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    let c = first_coll(&r);
    assert_eq!(c.text_of(a::STATUS), Some("1"));
    assert!(!c.has(a::MORE_AVAILABLE));
    let adds: Vec<&Element> = c.find(a::COMMANDS).unwrap().find_all(a::ADD).collect();
    assert_eq!(adds.len(), 2);
    let newest = adds[0];
    assert_eq!(newest.text_of(a::SERVER_ID), Some(format!("{inbox_id}:1").as_str()));
    let nad = newest.find(a::APPLICATION_DATA).unwrap();
    assert_eq!(nad.text_of(em::SUBJECT), Some("With attachment"));
    assert_eq!(nad.text_of(em::READ), Some("1"));
    let att = nad.find(ab::ATTACHMENTS).unwrap().find(ab::ATTACHMENT).unwrap();
    assert_eq!(att.text_of(ab::DISPLAY_NAME), Some("a.pdf"));
    assert_eq!(att.text_of(ab::METHOD), Some("1"));
    let oldest = adds[1];
    let sid = oldest.text_of(a::SERVER_ID).unwrap().to_owned();
    assert_eq!(sid, format!("{inbox_id}:2"));
    let ad = oldest.find(a::APPLICATION_DATA).unwrap();
    assert_eq!(ad.text_of(em::SUBJECT), Some("Hello there"));
    assert_eq!(ad.text_of(em::FROM), Some("\"Alice\" <alice@example.com>"));
    // A local recipient with no name in the header shows its mailbox display name (the resolved recipient).
    assert_eq!(ad.text_of(em::TO), Some("\"Bob\" <bob@example.com>"));
    assert_eq!(ad.text_of(em::DISPLAY_TO), Some("Bob"));
    assert_eq!(ad.text_of(em::READ), Some("0"));
    assert_eq!(ad.text_of(em::DATE_RECEIVED).map(|s| s.ends_with(".000Z")), Some(true));
    assert_eq!(ad.text_of(em::MESSAGE_CLASS), Some("IPM.Note"));
    let body = ad.find(ab::BODY).unwrap();
    assert_eq!(body.text_of(ab::TYPE), Some("1"));
    assert_eq!(body.text_of(ab::DATA), Some("Body text\r\n"));
    // Exchange writes Truncated only when it is 1 (AirSyncBodyPartProperty / AirSyncContentProperty).
    assert!(!body.has(ab::TRUNCATED));
    // An Add always lists Flag (empty when unflagged) after InternetCPID and Categories (empty) last, as the lab does.
    let order: Vec<_> = ad.children.iter().map(|c| c.tag).collect();
    let pos = |t| order.iter().position(|x| *x == t).unwrap();
    assert!(pos(em::INTERNET_CPID) < pos(em::FLAG) && pos(em::FLAG) < pos(em::CONTENT_CLASS));
    assert!(ad.find(em::FLAG).unwrap().children.is_empty());
    assert_eq!(*order.last().unwrap(), em::CATEGORIES);
    assert!(!ad.has(ex_wbxml::tags::email2::IS_DRAFT), "IsDraft is 16.0+");
    assert!(ad.has(ex_wbxml::tags::email2::CONVERSATION_ID));
    // The lab stores these ASCII bodies as us-ascii: InternetCPID 20127 (BodySchema.InternetCpid).
    assert_eq!(ad.text_of(em::INTERNET_CPID), Some("20127"));
    let key2 = key_of(c);

    // A new message appended through the store shows up as an Add.
    let m3 = e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&key2, &inbox_id, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    let c = first_coll(&r);
    let cmds = c.find(a::COMMANDS).unwrap();
    assert_eq!(cmds.children.len(), 1);
    assert_eq!(cmds.children[0].tag, a::ADD);
    assert_eq!(cmds.children[0].text_of(a::SERVER_ID), Some(format!("{inbox_id}:3").as_str()));
    let key3 = key_of(c);
    let _ = m3;

    // A server-side flag change arrives as Change with Read.
    e.store.set_flags(e.bob, m1.id, Flags::SEEN.with(Flags::FLAGGED), None).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&key3, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    let c = first_coll(&r);
    let ch = c.find(a::COMMANDS).unwrap().find(a::CHANGE).unwrap();
    assert_eq!(ch.text_of(a::SERVER_ID), Some(sid.as_str()));
    let ad = ch.find(a::APPLICATION_DATA).unwrap();
    assert_eq!(ad.text_of(em::READ), Some("1"));
    assert_eq!(ad.find(em::FLAG).unwrap().text_of(em::STATUS), Some("2"));
    assert_eq!(ad.text_of(em::SUBJECT), Some("Hello there"));
    assert!(ad.text_of(em::DATE_RECEIVED).is_some());
    assert!(ad.find(ab::BODY).is_some());
    let key4 = key_of(c);

    // A server-side delete arrives as Delete; a move out of the folder too.
    e.store.delete_item(e.bob, m1.id).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&key4, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    let c = first_coll(&r);
    let del = c.find(a::COMMANDS).unwrap().find(a::DELETE).unwrap();
    assert_eq!(del.text_of(a::SERVER_ID), Some(sid.as_str()));
    let key5 = key_of(c);

    // Nothing changed -> no Commands.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key5, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await;
    assert!(r.body.is_empty(), "nothing new is an empty answer");
}

#[tokio::test]
async fn sync_status_for_bad_keys_and_collections() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let (key, _) = prime(&e, &inbox_id, vec![]).await;
    // Unknown key -> collection status 3 and the client must restart.
    let r = e.cmd("Sync", &sync_req(vec![coll("99999", &inbox_id, vec![])])).await.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("3"));
    // A key that is not a number: status 3 echoing key 0.
    let r = e.cmd("Sync", &sync_req(vec![coll("abc", &inbox_id, vec![])])).await.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("3"));
    assert_eq!(first_coll(&r).text_of(a::SYNC_KEY), Some("0"));
    // Unknown collection -> Sync/Status 8 for the whole request.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, "4242", vec![])])).await.xml();
    assert!(!r.has(a::COLLECTIONS));
    assert_eq!(r.text_of(a::STATUS), Some("8"));
    // Key 0 with commands -> Sync/Status 4.
    let cmds = Element::new(a::COMMANDS).with(Element::new(a::DELETE).with(t(a::SERVER_ID, "1:1")));
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![cmds])])).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("4"));
    // Request validator: wrong root, a collection without CollectionId, a duplicate collection, a Wait that is
    // not a number, Wait together with HeartbeatInterval -> Sync/Status 4.
    let r = e.cmd("Sync", &foldersync("0")).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("4"));
    let no_id = Element::new(a::COLLECTION).with(t(a::SYNC_KEY, 0));
    assert_eq!(e.cmd("Sync", &sync_req(vec![no_id])).await.xml().text_of(a::STATUS), Some("4"));
    let dup = sync_req(vec![coll(0, &inbox_id, vec![]), coll(0, &inbox_id, vec![])]);
    assert_eq!(e.cmd("Sync", &dup).await.xml().text_of(a::STATUS), Some("4"));
    let mut bad_wait = sync_req(vec![coll(&key, &inbox_id, vec![])]);
    bad_wait.push(t(a::WAIT, "abc"));
    assert_eq!(e.cmd("Sync", &bad_wait).await.xml().text_of(a::STATUS), Some("4"));
    let mut both = sync_req(vec![coll(&key, &inbox_id, vec![])]);
    both.push(t(a::WAIT, 1));
    both.push(t(a::HEARTBEAT_INTERVAL, 60));
    assert_eq!(e.cmd("Sync", &both).await.xml().text_of(a::STATUS), Some("4"));
    // No collections -> status 4; bad Wait -> status 14 with a limit.
    let r = e.cmd("Sync", &Element::new(a::SYNC)).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("4"));
    let mut req = sync_req(vec![coll(&key, &inbox_id, vec![])]);
    req.push(t(a::WAIT, 120));
    let r = e.cmd("Sync", &req).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("14"));
    assert_eq!(r.text_of(a::LIMIT), Some("59"));
    // Key 0 restarts a collection: previously synced items are sent again.
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let (key, c) = prime(&e, &inbox_id, vec![]).await;
    assert_eq!(c.find(a::COMMANDS).unwrap().children.len(), 1);
    let (_, c) = prime(&e, &inbox_id, vec![]).await;
    assert_eq!(c.find(a::COMMANDS).unwrap().children.len(), 1, "key 0 resets the client's knowledge (key {key})");
}

#[tokio::test]
async fn sync_key_replay_resends_the_same_batch() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![])])).await.xml();
    let key = key_of(first_coll(&r));
    let req = sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1)])]);
    let r1 = e.cmd("Sync", &req).await.xml();
    // The client never got r1 and repeats the request with the same key.
    let r2 = e.cmd("Sync", &req).await.xml();
    let c1 = first_coll(&r1);
    let c2 = first_coll(&r2);
    assert_eq!(c2.text_of(a::STATUS), Some("1"));
    assert_eq!(c1.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID), c2.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID));
    assert_ne!(key_of(c1), key_of(c2));
    // Continuing with the newest key works and sees nothing new.
    let r3 = e.cmd("Sync", &sync_req(vec![coll(key_of(c2), &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await;
    assert!(r3.body.is_empty(), "nothing new is an empty answer");
}

/// An unknown key is State 3, but the key is recorded as the recovery sync key; the next request with that
/// key and no client operations recovers to the last completed state and is a null sync (the lab answers it empty).
#[tokio::test]
async fn a_stale_key_is_recorded_and_the_next_request_without_commands_recovers() {
    let e = env().await;
    let inbox_id = folder_ids(&e).await["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![])])).await.xml();
    let k1 = key_of(first_coll(&r));
    let r = e.cmd("Sync", &sync_req(vec![coll(&k1, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    let stale = key_of(first_coll(&r));
    // Move on two generations; the old key is then neither current nor previous.
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![])])).await.xml();
    let k3 = key_of(first_coll(&r));
    let r = e.cmd("Sync", &sync_req(vec![coll(&k3, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    let _current = key_of(first_coll(&r));
    // The first presentation is InvalidSyncKey and records the recovery key.
    let req = sync_req(vec![coll(&stale, &inbox_id, vec![t(a::GET_CHANGES, 1)])]);
    let r = e.cmd("Sync", &req).await.xml();
    let c = first_coll(&r);
    assert_eq!(c.text_of(a::STATUS), Some("3"));
    assert_eq!(c.text_of(a::SYNC_KEY), Some(stale.as_str()));
    // The repeated request (no commands) is the recovery sync: the last completed state has nothing new.
    let r = e.cmd("Sync", &req).await;
    assert_eq!((r.status, r.body.len()), (StatusCode::OK, 0));
}

#[tokio::test]
async fn earlier_deletes_are_not_reported_again_but_a_lost_response_is_replayed() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let m1 = e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let (key, _) = prime(&e, &inbox_id, vec![]).await;
    e.store.purge_item(e.bob, m1.id).await.unwrap();
    let req = sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1)])]);
    let r1 = e.cmd("Sync", &req).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r1)).iter().map(|c| c.0).collect::<Vec<_>>(), vec!["Delete"]);
    // The response was lost: the same request redelivers the delete.
    let r2 = e.cmd("Sync", &req).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r2)).iter().map(|c| c.0).collect::<Vec<_>>(), vec!["Delete"]);
    // A later sync with the newest key reports only what is new, not the earlier delete.
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let r3 = e.cmd("Sync", &sync_req(vec![coll(key_of(first_coll(&r2)), &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r3)).iter().map(|c| c.0).collect::<Vec<_>>(), vec!["Add"]);
}

/// The change lists a response needs are read in pages: a window of 100 on a folder of 1,100 messages (more than a page
/// of 512), a time filter that drops nearly every message, and 600 deletions (more than a page of tombstones).
#[tokio::test]
async fn sync_pages_through_large_folders_and_finds_sparse_changes() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let old = chrono::Utc::now() - chrono::Duration::days(400);
    let mut all = Vec::new();
    for i in 0..1100 {
        let at = if i == 400 || i == 900 { chrono::Utc::now() - chrono::Duration::hours(1) } else { old + chrono::Duration::minutes(i) };
        all.push(e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], Some(at)).await.unwrap().id);
    }
    // A filter of the last 3 days: two messages of 1,100, found although the first 512 changes hold none of them.
    let filter = || vec![Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, 2))];
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, filter())])).await.xml();
    let key = key_of(first_coll(&r));
    let mut extra = vec![t(a::GET_CHANGES, 1), t(a::WINDOW_SIZE, 100)];
    extra.extend(filter());
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, extra)])).await.xml();
    let c = first_coll(&r);
    assert_eq!(c.find(a::COMMANDS).unwrap().find_all(a::ADD).count(), 2);
    assert!(!c.has(a::MORE_AVAILABLE));

    // Without a filter: pages of 100 deliver every message exactly once.
    let nofilter = || vec![Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, 0))];
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, nofilter())])).await.xml();
    let mut key = key_of(first_coll(&r));
    let mut seen = std::collections::HashSet::new();
    let mut pages = 0;
    loop {
        let mut extra = vec![t(a::GET_CHANGES, 1), t(a::WINDOW_SIZE, 100)];
        extra.extend(nofilter());
        let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, extra)])).await;
        pages += 1;
        if r.body.is_empty() {
            // Exchange's first walk fills the window before it looks for more, so the full last page reported
            // MoreAvailable and this request found nothing.
            break;
        }
        let c = r.xml();
        let c = first_coll(&c);
        for (kind, id) in cmd_kinds(c) {
            assert_eq!(kind, "Add");
            assert!(seen.insert(id), "delivered twice");
        }
        key = key_of(c);
        if !c.has(a::MORE_AVAILABLE) {
            break;
        }
        assert!(pages < 20);
    }
    assert_eq!((seen.len(), pages), (1100, 12));

    // 600 deletions: pages of 50 deliver every Delete once; the last page is the end.
    for id in &all[..600] {
        e.store.purge_item(e.bob, *id).await.unwrap();
    }
    let mut deleted = std::collections::HashSet::new();
    let mut pages = 0;
    loop {
        let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), t(a::WINDOW_SIZE, 50)])])).await.xml();
        let c = first_coll(&r);
        for (kind, id) in cmd_kinds(c) {
            assert_eq!(kind, "Delete");
            assert!(seen.contains(&id) && deleted.insert(id), "unknown or repeated delete");
        }
        pages += 1;
        key = key_of(c);
        if !c.has(a::MORE_AVAILABLE) {
            break;
        }
        assert!(pages < 20);
    }
    assert_eq!((deleted.len(), pages), (600, 12));
    // Nothing is left.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), t(a::WINDOW_SIZE, 50)])])).await;
    assert!(r.body.is_empty());
}

/// A message older than a new time filter that the device already has is still changed on the device.
#[tokio::test]
async fn a_time_filter_does_not_hide_changes_to_messages_the_device_has() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let old = chrono::Utc::now() - chrono::Duration::days(400);
    let m_old = e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], Some(old)).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], Some(old + chrono::Duration::days(1))).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], Some(chrono::Utc::now())).await.unwrap();
    let nofilter = || vec![Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, 0))];
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, nofilter())])).await.xml();
    let key = key_of(first_coll(&r));
    let mut extra = vec![t(a::GET_CHANGES, 1)];
    extra.extend(nofilter());
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, extra)])).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r)).len(), 3);
    let key = key_of(first_coll(&r));
    e.store.set_flags(e.bob, m_old.id, Flags::SEEN, None).await.unwrap();
    // A filter of the last 3 days now: the old message the device has is a Change, the other old one stays unknown.
    let mut extra = vec![t(a::GET_CHANGES, 1)];
    extra.push(Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, 2)));
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, extra)])).await.xml();
    let kinds: Vec<&str> = cmd_kinds(first_coll(&r)).iter().map(|c| c.0).collect();
    assert_eq!(kinds, vec!["Change"]);
}

/// Exchange walks a change batch on a snapshot of the mailbox: mail that arrives while the pages are built is left to
/// the sync after the batch, never skipped by its watermark.
#[tokio::test]
async fn mail_arriving_during_a_paged_batch_is_not_lost() {
    let e = env().await;
    let inbox_id = folder_ids(&e).await["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    for _ in 0..2 {
        e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    }
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![])])).await.xml();
    let mut key = key_of(first_coll(&r));
    // First page (one item) starts the walk; a message arrives before the next page.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), t(a::WINDOW_SIZE, 1)])])).await.xml();
    let c = first_coll(&r);
    assert!(c.has(a::MORE_AVAILABLE));
    key = key_of(c);
    let late: &[u8] = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: Late arrival\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nLate\r\n";
    e.store.append_message(e.bob, inbox.id, late, Flags::default(), &[], None).await.unwrap();
    // Walk on until nothing is left (the last full page may be followed by one empty answer), collecting what is
    // delivered; the message that arrived during the walk must show up exactly once, after the batch's snapshot.
    let mut subjects: Vec<String> = Vec::new();
    let mut pages = 0;
    loop {
        let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), t(a::WINDOW_SIZE, 1)])])).await;
        if r.body.is_empty() {
            break;
        }
        let doc = r.xml();
        let c = first_coll(&doc);
        if let Some(cmds) = c.find(a::COMMANDS) {
            for add in cmds.find_all(a::ADD) {
                subjects.push(add.find(a::APPLICATION_DATA).unwrap().text_of(em::SUBJECT).unwrap_or_default().to_owned());
            }
        }
        key = key_of(c);
        pages += 1;
        assert!(pages < 10);
        if !c.has(a::MORE_AVAILABLE) {
            break;
        }
    }
    // One old message was delivered before the late one arrived; the walk then delivers the other old message and,
    // in the sync that follows the batch, the late one.
    assert_eq!(subjects.iter().filter(|s| *s == "Late arrival").count(), 1, "{subjects:?}");
    assert_eq!(subjects.iter().filter(|s| *s == "Hello there").count(), 1, "{subjects:?}");
}

#[tokio::test]
async fn sync_window_and_more_available() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    for _ in 0..5 {
        e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    }
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![])])).await.xml();
    let mut key = key_of(first_coll(&r));
    let mut seen = Vec::new();
    for round in 0..3 {
        let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), t(a::WINDOW_SIZE, 2)])])).await.xml();
        let c = first_coll(&r);
        let adds = c.find(a::COMMANDS).unwrap().find_all(a::ADD).count();
        seen.push(adds);
        key = key_of(c);
        assert_eq!(c.has(a::MORE_AVAILABLE), round < 2, "round {round}");
    }
    assert_eq!(seen, vec![2, 2, 1]);
    // GetItemEstimate before the last batch would have said how many remain; now zero.
    let est = Element::new(ge::GET_ITEM_ESTIMATE).with(
        Element::new(ge::COLLECTIONS).with(Element::new(ge::COLLECTION).with(t(a::SYNC_KEY, &key)).with(t(ge::COLLECTION_ID, &inbox_id))),
    );
    let r = e.cmd("GetItemEstimate", &est).await.xml();
    let resp = r.find(ge::RESPONSE).unwrap();
    assert_eq!(resp.text_of(ge::STATUS), Some("1"));
    assert_eq!(resp.find(ge::COLLECTION).unwrap().text_of(ge::ESTIMATE), Some("0"));
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let r = e.cmd("GetItemEstimate", &est).await.xml();
    assert_eq!(r.find(ge::RESPONSE).unwrap().find(ge::COLLECTION).unwrap().text_of(ge::ESTIMATE), Some("1"));
    // Key 0 is "sync state not primed" (3, with the collection id and no estimate); a wrong key is status 4.
    let est0 = Element::new(ge::GET_ITEM_ESTIMATE).with(
        Element::new(ge::COLLECTIONS).with(Element::new(ge::COLLECTION).with(t(a::SYNC_KEY, 0)).with(t(ge::COLLECTION_ID, &inbox_id))),
    );
    let r0 = e.cmd("GetItemEstimate", &est0).await.xml();
    assert_eq!(r0.find(ge::RESPONSE).unwrap().text_of(ge::STATUS), Some("3"));
    let c0 = r0.find(ge::RESPONSE).unwrap().find(ge::COLLECTION).unwrap();
    assert_eq!(c0.text_of(ge::COLLECTION_ID), Some(inbox_id.as_str()));
    assert!(!c0.has(ge::ESTIMATE));
    let bad = Element::new(ge::GET_ITEM_ESTIMATE).with(
        Element::new(ge::COLLECTIONS).with(Element::new(ge::COLLECTION).with(t(a::SYNC_KEY, 555)).with(t(ge::COLLECTION_ID, &inbox_id))),
    );
    assert_eq!(e.cmd("GetItemEstimate", &bad).await.xml().find(ge::RESPONSE).unwrap().text_of(ge::STATUS), Some("4"));
}

#[tokio::test]
async fn client_changes_read_flag_delete_and_fetch() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let m1 = e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let m2 = e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let (key, first) = prime(&e, &inbox_id, vec![]).await;
    // The first walk sends the newest delivery first, so map the ServerIds by subject instead of assuming an order.
    let adds: Vec<&Element> = first.find(a::COMMANDS).unwrap().find_all(a::ADD).collect();
    let sid_of = |subject: &str| {
        adds.iter()
            .find(|x| x.find(a::APPLICATION_DATA).and_then(|d| d.text_of(em::SUBJECT)) == Some(subject))
            .and_then(|x| x.text_of(a::SERVER_ID))
            .unwrap()
            .to_owned()
    };
    let sid1 = sid_of("Hello there");
    let sid2 = sid_of("With attachment");

    // Mark #1 read and flagged; the change is applied and not echoed back.
    let cmds = Element::new(a::COMMANDS).with(
        Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid1)).with(
            Element::new(a::APPLICATION_DATA)
                .with(t(em::READ, 1))
                .with(Element::new(em::FLAG).with(t(em::FLAG_TYPE, "Flag for follow up")).with(t(em::STATUS, 2))),
        ),
    );
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), cmds])])).await.xml();
    let c = first_coll(&r);
    assert_eq!(c.text_of(a::STATUS), Some("1"));
    assert!(!c.has(a::COMMANDS), "own change must not be echoed: {c:?}");
    let it = e.store.item(e.bob, m1.id).await.unwrap();
    assert!(it.flags.contains(Flags::SEEN) && it.flags.contains(Flags::FLAGGED));
    let key = key_of(c);
    // Still nothing on the following sync.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await;
    assert!(r.body.is_empty(), "nothing new is an empty answer (the key stays)");

    // Un-read and un-flag.
    let cmds = Element::new(a::COMMANDS).with(
        Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid1)).with(Element::new(a::APPLICATION_DATA).with(t(em::READ, 0)).with(Element::new(em::FLAG))),
    );
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![cmds])])).await.xml();
    let key = key_of(first_coll(&r));
    let it = e.store.item(e.bob, m1.id).await.unwrap();
    assert!(!it.flags.contains(Flags::SEEN) && !it.flags.contains(Flags::FLAGGED));

    // Fetch inside Sync returns the full item.
    let cmds = Element::new(a::COMMANDS).with(Element::new(a::FETCH).with(t(a::SERVER_ID, &sid2)));
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![body_opts(), cmds])])).await.xml();
    let c = first_coll(&r);
    let f = c.find(a::RESPONSES).unwrap().find(a::FETCH).unwrap();
    assert_eq!(f.text_of(a::STATUS), Some("1"));
    assert_eq!(f.find(a::APPLICATION_DATA).unwrap().text_of(em::SUBJECT), Some("With attachment"));
    let key = key_of(c);

    // Delete moves to Deleted Items (DeletesAsMoves defaults to true); the deletion is not echoed.
    let cmds = Element::new(a::COMMANDS).with(Element::new(a::DELETE).with(t(a::SERVER_ID, &sid1)));
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), cmds])])).await.xml();
    let c = first_coll(&r);
    assert!(!c.has(a::COMMANDS));
    let deleted = e.store.folder_by_role(e.bob, FolderRole::DeletedItems).await.unwrap();
    assert_eq!(e.store.item(e.bob, m1.id).await.unwrap().folder_id, deleted.id);
    let key = key_of(c);

    // Delete in Deleted Items is permanent; DeletesAsMoves=0 deletes straight away.
    let cmds = Element::new(a::COMMANDS).with(Element::new(a::DELETE).with(t(a::SERVER_ID, &sid2)));
    e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::DELETES_AS_MOVES, 0), cmds])])).await.xml();
    // A soft delete; the item moves to Recoverable Items\Deletions.
    let dumpster = e.store.dumpster_folder(e.bob, ex_store::DumpsterFolder::Deletions).await.unwrap();
    assert_eq!(e.store.item(e.bob, m2.id).await.unwrap().folder_id, dumpster.id);

    // Unknown ServerId in a Delete -> per-item status 8 in Responses.
    let (key, _) = prime(&e, &inbox_id, vec![]).await;
    let cmds = Element::new(a::COMMANDS).with(Element::new(a::DELETE).with(t(a::SERVER_ID, format!("{inbox_id}:99"))));
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![cmds])])).await.xml();
    let resp = first_coll(&r).find(a::RESPONSES).unwrap().find(a::DELETE).unwrap();
    assert_eq!(resp.text_of(a::STATUS), Some("8"));
}

/// A client completes a flag (`Flag` Status 1 with `CompleteTime`): the store keeps it complete (not `\\Flagged`), and the
/// server's own change of the flag is reported with Status 1 and the time.
#[tokio::test]
async fn flag_complete_is_kept_and_reported() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let m1 = e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let (key, first) = prime(&e, &inbox_id, vec![]).await;
    let sid = first.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
    let cmds = Element::new(a::COMMANDS).with(
        Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(
            Element::new(a::APPLICATION_DATA).with(
                Element::new(em::FLAG).with(t(em::FLAG_TYPE, "Flag for follow up")).with(t(em::STATUS, 1)).with(t(em::COMPLETE_TIME, "2026-12-10T15:30:00.000Z")),
            ),
        ),
    );
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), cmds])])).await.xml();
    let c = first_coll(&r);
    assert_eq!(c.text_of(a::STATUS), Some("1"));
    let it = e.store.item(e.bob, m1.id).await.unwrap();
    assert!(it.flags.contains(Flags::FLAG_COMPLETE) && !it.flags.contains(Flags::FLAGGED));
    let info = e.store.follow_up_info(e.bob, &it).await;
    assert_eq!(info.complete_time.map(|t| t.to_rfc3339()), Some("2026-12-10T15:30:00+00:00".to_owned()));
    let key = key_of(c);

    // The server completes it at another time (another protocol): the next Sync carries Status 1 and CompleteTime.
    let at = chrono::DateTime::parse_from_rfc3339("2026-12-11T08:00:00Z").unwrap().with_timezone(&chrono::Utc);
    e.store.set_follow_up(e.bob, m1.id, ex_store::followup::FollowUp::Complete { time: Some(at) }).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    let ch = first_coll(&r).find(a::COMMANDS).unwrap().find(a::CHANGE).unwrap();
    let flag = ch.find(a::APPLICATION_DATA).unwrap().find(em::FLAG).unwrap();
    assert_eq!(flag.text_of(em::STATUS), Some("1"));
    assert_eq!(flag.text_of(em::COMPLETE_TIME), Some("2026-12-11T08:00:00.000Z"));
}

#[tokio::test]
async fn deleted_items_show_up_in_their_collection_and_moveitems() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let (inbox_id, deleted_id) = (ids["Inbox"].clone(), ids["Deleted Items"].clone());
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let (ikey, _) = prime(&e, &inbox_id, vec![]).await;
    let (dkey, _) = prime(&e, &deleted_id, vec![]).await;

    let mv_req = Element::new(mv::MOVE_ITEMS).with(
        Element::new(mv::MOVE).with(t(mv::SRC_MSG_ID, format!("{inbox_id}:1"))).with(t(mv::SRC_FLD_ID, &inbox_id)).with(t(mv::DST_FLD_ID, &deleted_id)),
    );
    let r = e.cmd("MoveItems", &mv_req).await.xml();
    let resp = r.find(mv::RESPONSE).unwrap();
    assert_eq!(resp.text_of(mv::STATUS), Some("3"));
    assert_eq!(resp.text_of(mv::DST_MSG_ID), Some(format!("{deleted_id}:1").as_str()));
    // MoveItemsCommand only updates the folder id mapping, never the per-folder sync states: the next Sync of
    // the source reports a Delete, that of the destination an Add (lab recording, scripts tests/live/eas_client.py).
    let r = e.cmd("Sync", &sync_req(vec![coll(&ikey, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r)), vec![("Delete", format!("{inbox_id}:1"))]);
    let ikey = key_of(first_coll(&r));
    let r = e.cmd("Sync", &sync_req(vec![coll(&dkey, &deleted_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r)), vec![("Add", format!("{deleted_id}:1"))]);
    let dkey = key_of(first_coll(&r));
    // Moving it again to the same folder -> 4; bad source -> 1; bad destination -> 2.
    let again = |src: &str, sf: &str, df: &str| Element::new(mv::MOVE_ITEMS).with(Element::new(mv::MOVE).with(t(mv::SRC_MSG_ID, src)).with(t(mv::SRC_FLD_ID, sf)).with(t(mv::DST_FLD_ID, df)));
    let st = |r: Resp| r.xml().find(mv::RESPONSE).unwrap().text_of(mv::STATUS).unwrap().to_owned();
    assert_eq!(st(e.cmd("MoveItems", &again(&format!("{deleted_id}:1"), &deleted_id, &deleted_id)).await), "4");
    assert_eq!(st(e.cmd("MoveItems", &again("9:9", "9", &deleted_id)).await), "1");
    assert_eq!(st(e.cmd("MoveItems", &again(&format!("{deleted_id}:1"), &deleted_id, "777")).await), "2");
    // A server-side move into the Inbox shows up as Add there.
    let item = e.store.items(e.bob, e.store.folder_by_role(e.bob, FolderRole::DeletedItems).await.unwrap().id).await.unwrap().remove(0);
    e.store.move_item(e.bob, item.id, inbox.id).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&dkey, &deleted_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    assert!(first_coll(&r).find(a::COMMANDS).unwrap().has(a::DELETE));
    let r = e.cmd("Sync", &sync_req(vec![coll(&ikey, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    assert!(first_coll(&r).find(a::COMMANDS).unwrap().has(a::ADD));
}

#[tokio::test]
async fn sync_supports_16_1_and_multiple_collections() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let (inbox_id, sent_id) = (ids["Inbox"].clone(), ids["Sent Items"].clone());
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let r = e.cmd_v("16.1", "Sync", &sync_req(vec![coll(0, &inbox_id, vec![]), coll(0, &sent_id, vec![])])).await.xml();
    let colls: Vec<&Element> = r.find(a::COLLECTIONS).unwrap().find_all(a::COLLECTION).collect();
    assert_eq!(colls.len(), 2);
    let k = key_of(colls[0]);
    let opts = Element::new(a::OPTIONS).with(
        Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 2)).with(t(ab::TRUNCATION_SIZE, 100)).with(t(ab::PREVIEW, 20)),
    );
    let r = e.cmd_v("16.1", "Sync", &sync_req(vec![coll(&k, &inbox_id, vec![t(a::GET_CHANGES, 1), opts])])).await.xml();
    let c = first_coll(&r);
    // 12.1+ identifies collections by CollectionId, not Class.
    assert!(!c.has(a::CLASS));
    let ad = c.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().find(a::APPLICATION_DATA).unwrap();
    let body = ad.find(ab::BODY).unwrap();
    assert_eq!(body.text_of(ab::TYPE), Some("2"));
    assert!(body.text_of(ab::DATA).unwrap().contains("<html>"));
    assert_eq!(body.text_of(ab::PREVIEW), Some("Body text"));
    // 16.0+ (EmailPrototypeSchemaState V160): IsDraft follows Categories.
    let order: Vec<_> = ad.children.iter().map(|c| c.tag).collect();
    assert_eq!(order[order.len() - 2..], [em::CATEGORIES, ex_wbxml::tags::email2::IS_DRAFT]);
    assert_eq!(ad.text_of(ex_wbxml::tags::email2::IS_DRAFT), Some("0"));
}

// ---------------------------------------------------------------------- ItemOperations

#[tokio::test]
async fn item_operations_fetch_item_and_attachment() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let (_, c) = prime(&e, &inbox_id, vec![]).await;
    let ad = c.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().find(a::APPLICATION_DATA).unwrap().clone();
    let fr = ad.find(ab::ATTACHMENTS).unwrap().find(ab::ATTACHMENT).unwrap().text_of(ab::FILE_REFERENCE).unwrap().to_owned();

    // Exchange (lab): the reference is URL-encoded and the attachment list precedes the body.
    assert!(fr.contains("%3a") && !fr.contains(':'), "{fr}");
    assert!(ad.children.iter().position(|c| c.tag == ab::ATTACHMENTS) < ad.children.iter().position(|c| c.tag == ab::BODY));
    let fetch_att = |range: Option<&str>| {
        let mut f = Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(ab::FILE_REFERENCE, &fr));
        if let Some(r) = range {
            f.push(Element::new(io::OPTIONS).with(t(io::RANGE, r)));
        }
        Element::new(io::ITEM_OPERATIONS).with(f)
    };
    let r = e.cmd("ItemOperations", &fetch_att(None)).await.xml();
    assert_eq!(r.text_of(io::STATUS), Some("1"));
    let f = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap();
    assert_eq!(f.text_of(io::STATUS), Some("1"));
    let props = f.find(io::PROPERTIES).unwrap();
    // Base64 text (BaseAttachmentFetchProvider, DoBase64Conversion).
    assert_eq!(props.find(io::DATA).unwrap().text.as_deref(), Some("SGVsbG8gd29ybGQ="));
    assert_eq!(props.text_of(ab::CONTENT_TYPE), Some("application/pdf"));
    // No Range/Total without a range; the content type comes before the data.
    assert!(!props.has(io::TOTAL) && !props.has(io::RANGE));
    assert!(props.children.iter().position(|c| c.tag == ab::CONTENT_TYPE) < props.children.iter().position(|c| c.tag == io::DATA));
    let r = e.cmd("ItemOperations", &fetch_att(Some("0-4"))).await.xml();
    let props = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().find(io::PROPERTIES).unwrap();
    assert_eq!(props.find(io::DATA).unwrap().text.as_deref(), Some("SGVsbG8="));
    assert_eq!(props.text_of(io::TOTAL), Some("11"));

    // Fetch of the item by ServerId with an HTML body request.
    let item_fetch = Element::new(io::ITEM_OPERATIONS).with(
        Element::new(io::FETCH)
            .with(t(io::STORE, "Mailbox"))
            .with(t(a::SERVER_ID, format!("{inbox_id}:1")))
            .with(t(a::COLLECTION_ID, &inbox_id))
            .with(Element::new(io::OPTIONS).with(Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 1)))),
    );
    let r = e.cmd("ItemOperations", &item_fetch).await.xml();
    let f = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap();
    assert_eq!(f.text_of(a::CLASS), Some("Email"));
    assert_eq!(f.find(io::PROPERTIES).unwrap().text_of(em::SUBJECT), Some("With attachment"));
    // Bad references -> status 6.
    let bad = Element::new(io::ITEM_OPERATIONS).with(Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(ab::FILE_REFERENCE, "99:99:0")));
    let r = e.cmd("ItemOperations", &bad).await.xml();
    assert_eq!(r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().text_of(io::STATUS), Some("6"));
    // Another user cannot reach it with the same reference.
    let req = Env::post_req("alice@example.com", "ItemOperations", "14.1", "DEV1", Some(&fetch_att(None)));
    let r = e.send(req).await.xml();
    assert_eq!(r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().text_of(io::STATUS), Some("6"));
}

#[tokio::test]
async fn conversation_id_and_index_come_from_the_stamped_index_and_topic() {
    // XsoConversationIndexProperty (ConversationIndex.ComponentsToByteArray: header bytes 1..6 then the child blocks).
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let mut idx = vec![1u8, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE];
    idx.extend_from_slice(&[7u8; 16]);
    idx.extend_from_slice(&[1, 2, 3, 4, 5]);
    let thread = base64::engine::general_purpose::STANDARD.encode(&idx);
    let first = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: Quarterly plan\r\nMessage-ID: <c1@example.com>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\n\r\nA\r\n".to_vec();
    let reply = format!("From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: RE: Quarterly plan\r\nMessage-ID: <c2@example.com>\r\nThread-Index: {thread}\r\nDate: Thu, 03 Dec 2026 11:00:00 +0000\r\n\r\nB\r\n");
    e.store.append_message(e.bob, inbox.id, &first, Flags::default(), &[], None).await.unwrap();
    e.store.append_message(e.bob, inbox.id, reply.as_bytes(), Flags::default(), &[], None).await.unwrap();
    let (_, c) = prime(&e, &inbox_id, vec![]).await;
    let adds: Vec<&Element> = c.find(a::COMMANDS).unwrap().find_all(a::ADD).collect();
    assert_eq!(adds.len(), 2);
    let want_id = ex_store::conversation::hash_topic("Quarterly plan").to_vec();
    let mut seen = 0;
    for add in adds {
        let ad = add.find(a::APPLICATION_DATA).unwrap();
        let id = ad.find(ex_wbxml::tags::email2::CONVERSATION_ID).unwrap();
        let ix = ad.find(ex_wbxml::tags::email2::CONVERSATION_INDEX).unwrap();
        // The prefix does not change the conversation: both messages share the topic hash.
        assert_eq!(id.opaque.as_deref(), Some(want_id.as_slice()));
        let ix = ix.opaque.clone().unwrap();
        if ad.text_of(em::SUBJECT) == Some("RE: Quarterly plan") {
            assert_eq!(ix, [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 1, 2, 3, 4, 5]);
            seen += 1;
            // ItemOperations Fetch serves the same values.
            let sid = add.text_of(a::SERVER_ID).unwrap();
            let fetch = Element::new(io::ITEM_OPERATIONS).with(
                Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(a::SERVER_ID, sid)).with(t(a::COLLECTION_ID, &inbox_id)),
            );
            let r = e.cmd("ItemOperations", &fetch).await.xml();
            let p = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().find(io::PROPERTIES).unwrap();
            assert_eq!(p.find(ex_wbxml::tags::email2::CONVERSATION_ID).unwrap().opaque.as_deref(), Some(want_id.as_slice()));
            assert_eq!(p.find(ex_wbxml::tags::email2::CONVERSATION_INDEX).unwrap().opaque.as_deref(), Some(&ix[..]));
        } else {
            // A message without Thread-Index gets a new index: only the five header bytes, no child blocks.
            assert_eq!(ix.len(), 5);
            seen += 1;
        }
    }
    assert_eq!(seen, 2);
}

// ---------------------------------------------------------------------- Ping

#[tokio::test]
async fn ping_returns_when_a_message_arrives() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let (_, _) = prime(&e, &inbox_id, vec![]).await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();

    let ping = Element::new(pg::PING)
        .with(t(pg::HEARTBEAT_INTERVAL, 60))
        .with(Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, &inbox_id)).with(t(pg::CLASS, "Email"))));
    let app = e.app.clone();
    let req = Env::post_req("bob@example.com", "Ping", "14.1", "DEV1", Some(&ping));
    let started = std::time::Instant::now();
    let handle = tokio::spawn(async move { app.oneshot(req).await.unwrap() });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!handle.is_finished(), "ping must wait");
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let resp = tokio::time::timeout(std::time::Duration::from_secs(10), handle).await.expect("ping timed out").unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    let (parts, body) = resp.into_parts();
    assert_eq!(parts.status, StatusCode::OK);
    let r = decode(&axum::body::to_bytes(body, 1 << 20).await.unwrap()).unwrap();
    assert_eq!(r.text_of(pg::STATUS), Some("2"));
    assert_eq!(r.find(pg::FOLDERS).unwrap().text_of(pg::FOLDER), Some(inbox_id.as_str()));

    // Pending changes answer immediately; an empty Ping reuses the saved parameters.
    let r = e.send(Env::post_req("bob@example.com", "Ping", "14.1", "DEV1", None)).await.xml();
    assert_eq!(r.text_of(pg::STATUS), Some("2"));

    // Parameter errors.
    let bad_hbi = Element::new(pg::PING).with(t(pg::HEARTBEAT_INTERVAL, 5)).with(Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, &inbox_id))));
    let r = e.cmd("Ping", &bad_hbi).await.xml();
    assert_eq!(r.text_of(pg::STATUS), Some("5"));
    assert_eq!(r.text_of(pg::HEARTBEAT_INTERVAL), Some("60"));
    let unknown = Element::new(pg::PING).with(t(pg::HEARTBEAT_INTERVAL, 60)).with(Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, "4242")).with(t(pg::CLASS, "Email"))));
    assert_eq!(e.cmd("Ping", &unknown).await.xml().text_of(pg::STATUS), Some("7"));
    // A device that never sent parameters gets status 3 for an empty Ping.
    let r = e.send(Env::post_req("bob@example.com", "Ping", "14.1", "NEWDEV", None)).await.xml();
    assert_eq!(r.text_of(pg::STATUS), Some("3"));
}

/// The iPhone repeats its last Ping with an empty request: no body and no Content-Type header. Exchange answers an
/// empty Ping that does carry a Content-Type with HTTP 400 (PingCommand.ReadXmlRequest, InvalidContent) and a Ping
/// without parameters on file with Status 3. A Ping without a HeartbeatInterval reuses the stored one.
#[tokio::test]
async fn ping_empty_request_and_reused_parameters() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    prime(&e, &inbox_id, vec![]).await;
    let folders = Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, &inbox_id)).with(t(pg::CLASS, "Email")));
    // Folders without HeartbeatInterval and nothing stored: Status 3.
    let first = Element::new(pg::PING).with(folders.clone());
    assert_eq!(e.cmd("Ping", &first).await.xml().text_of(pg::STATUS), Some("3"));
    // A complete Ping stores both; a new message makes it answer at once.
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let full = Element::new(pg::PING).with(t(pg::HEARTBEAT_INTERVAL, 60)).with(folders.clone());
    assert_eq!(e.cmd("Ping", &full).await.xml().text_of(pg::STATUS), Some("2"));
    // Folders only: the stored interval is reused.
    assert_eq!(e.cmd("Ping", &first).await.xml().text_of(pg::STATUS), Some("2"));
    // Empty body, no Content-Type: the saved parameters.
    assert_eq!(e.send(Env::post_req("bob@example.com", "Ping", "14.1", "DEV1", None)).await.xml().text_of(pg::STATUS), Some("2"));
    // Empty body with a Content-Type: InvalidContent (Status 101 from 14.0 on, HTTP 400 before).
    let with_type = |version: &str| {
        Request::builder()
            .method("POST")
            .uri("/Microsoft-Server-ActiveSync?Cmd=Ping&User=bob@example.com&DeviceId=DEV1&DeviceType=iPhone")
            .header(header::AUTHORIZATION, basic("bob@example.com"))
            .header("MS-ASProtocolVersion", version)
            .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(e.send(with_type("14.1")).await.xml().text_of(pg::STATUS), Some("101"));
    assert_eq!(e.send(with_type("12.1")).await.status, StatusCode::BAD_REQUEST);
}

/// Waits (up to 60 s) until exactly `n` store-event subscribers exist, i.e. that many requests are hanging.
async fn hanging(e: &Env, n: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while e.store.change_subscribers() != n {
        assert!(std::time::Instant::now() < deadline, "expected {n} hanging requests, store has {}", e.store.change_subscribers());
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Exchange keys a hanging request by mailbox, device and command type (NotificationManager.GetOrCreateNotificationManager):
/// a newer Ping from the same device takes over and the older one answers at once with status 1
/// (PingCommand.ReleaseNotificationManager, NoChangesXml); a newer hanging Sync makes the older answer Status 16
/// (SyncCommand.SyncCollisionDetected). Another device's request is not touched.
#[tokio::test]
async fn a_newer_hanging_request_from_the_same_device_ends_the_older_one() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let (key, _) = prime(&e, &inbox_id, vec![]).await;
    let ping = |hbi: i64| {
        Element::new(pg::PING)
            .with(t(pg::HEARTBEAT_INTERVAL, hbi))
            .with(Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, &inbox_id)).with(t(pg::CLASS, "Email"))))
    };
    let spawn = |dev: &str, cmd: &str, body: &Element| {
        let app = e.app.clone();
        let req = Env::post_req("bob@example.com", cmd, "16.1", dev, Some(body));
        tokio::spawn(async move { app.oneshot(req).await.unwrap() })
    };
    // DEV2 learns the folders and syncs the Inbox, so its Ping has something to wait on.
    let r = e.send(Env::post_req("bob@example.com", "FolderSync", "16.1", "DEV2", Some(&foldersync("0")))).await.xml();
    let inbox2 = folder_map(&r)["Inbox"].clone();
    let r = e.send(Env::post_req("bob@example.com", "Sync", "16.1", "DEV2", Some(&sync_req(vec![coll(0, &inbox2, vec![])])))).await.xml();
    let k2 = key_of(first_coll(&r));
    e.send(Env::post_req("bob@example.com", "Sync", "16.1", "DEV2", Some(&sync_req(vec![coll(&k2, &inbox2, vec![t(a::GET_CHANGES, 1), body_opts()])])))).await;
    let ping2 = Element::new(pg::PING)
        .with(t(pg::HEARTBEAT_INTERVAL, 1500))
        .with(Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, &inbox2)).with(t(pg::CLASS, "Email"))));
    // A hanging request subscribes to store events right after it takes its hang slot (sync.rs `hang`, no await
    // in between), so the subscriber count says when a request is really hanging. Waiting on it (instead of a
    // fixed sleep) keeps a loaded machine from letting the "newer" request register before the "older" one.
    let base = e.store.change_subscribers();
    let first = spawn("DEV1", "Ping", &ping(1500));
    hanging(&e, base + 1).await;
    let other = spawn("DEV2", "Ping", &ping2);
    hanging(&e, base + 2).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!first.is_finished(), "ping must wait");
    let second = spawn("DEV1", "Ping", &ping(600));
    let resp = tokio::time::timeout(std::time::Duration::from_secs(60), first).await.expect("older ping still hanging").unwrap();
    let r = decode(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(r.text_of(pg::STATUS), Some("1"));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!second.is_finished(), "the newer ping keeps waiting");
    assert!(!other.is_finished(), "another device's ping is not ended");
    second.abort();
    other.abort();
    // Aborted requests drop their subscription asynchronously.
    hanging(&e, base).await;

    let mut req = sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1)])]);
    req.push(t(a::WAIT, 5));
    let first = spawn("DEV1", "Sync", &req);
    hanging(&e, base + 1).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!first.is_finished(), "sync must wait");
    let second = spawn("DEV1", "Sync", &req);
    let resp = tokio::time::timeout(std::time::Duration::from_secs(60), first).await.expect("older sync still hanging").unwrap();
    let r = decode(&axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(r.text_of(a::STATUS), Some("16"));
    second.abort();
}

#[tokio::test]
async fn sync_with_wait_returns_on_new_mail() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let (key, _) = prime(&e, &inbox_id, vec![]).await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let mut req = sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1)])]);
    req.push(t(a::WAIT, 1));
    let app = e.app.clone();
    let http = Env::post_req("bob@example.com", "Sync", "14.1", "DEV1", Some(&req));
    let handle = tokio::spawn(async move { app.oneshot(http).await.unwrap() });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!handle.is_finished());
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let resp = tokio::time::timeout(std::time::Duration::from_secs(10), handle).await.unwrap().unwrap();
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let r = decode(&body).unwrap();
    assert!(first_coll(&r).find(a::COMMANDS).unwrap().has(a::ADD));
}

// ---------------------------------------------------------------------- SendMail

fn send_mail(client_id: &str, mime: &str, save: bool) -> Element {
    let mut s = Element::new(cm::SEND_MAIL).with(t(cm::CLIENT_ID, client_id));
    if save {
        s.push(Element::new(cm::SAVE_IN_SENT_ITEMS));
    }
    s.with(Element::opaque(cm::MIME, mime.as_bytes().to_vec()))
}

#[tokio::test]
async fn sendmail_to_local_recipient() {
    let e = env().await;
    let mime = "From: bob@example.com\r\nTo: Alice <alice@example.com>\r\nSubject: Greetings\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHi Alice\r\n";
    let r = e.cmd("SendMail", &send_mail("c1", mime, true)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.is_empty(), "success is an empty 200");
    let inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
    let got = e.store.items(e.alice, inbox.id).await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].subject, "Greetings");
    let sent = e.store.folder_by_role(e.bob, FolderRole::SentItems).await.unwrap();
    let copies = e.store.items(e.bob, sent.id).await.unwrap();
    assert_eq!(copies.len(), 1);
    assert!(copies[0].flags.contains(Flags::SEEN));

    // Same ClientId again -> status 118 in the body; no second delivery.
    let r = e.cmd("SendMail", &send_mail("c1", mime, true)).await.xml();
    assert_eq!(r.tag, cm::SEND_MAIL);
    assert_eq!(r.text_of(cm::STATUS), Some("118"));
    assert_eq!(e.store.items(e.alice, inbox.id).await.unwrap().len(), 1);

    // Without SaveInSentItems no copy is stored; missing From is filled in.
    let mime2 = "To: alice@example.com\r\nSubject: No from\r\n\r\nbody\r\n";
    assert!(e.cmd("SendMail", &send_mail("c2", mime2, false)).await.body.is_empty());
    assert_eq!(e.store.items(e.bob, sent.id).await.unwrap().len(), 1);
    let got = e.store.items(e.alice, inbox.id).await.unwrap();
    assert_eq!(got.len(), 2);
    let raw = e.store.item_content(&got[1]).await.unwrap();
    assert!(String::from_utf8_lossy(&raw).contains("From: Bob <bob@example.com>"));

    // Errors: spoofed sender, no recipient, no MIME.
    let spoof = "From: alice@example.com\r\nTo: alice@example.com\r\nSubject: x\r\n\r\ny\r\n";
    assert_eq!(e.cmd("SendMail", &send_mail("c3", spoof, false)).await.xml().text_of(cm::STATUS), Some("120"));
    let none = "From: bob@example.com\r\nSubject: x\r\n\r\ny\r\n";
    assert_eq!(e.cmd("SendMail", &send_mail("c4", none, false)).await.xml().text_of(cm::STATUS), Some("119"));
    let empty = Element::new(cm::SEND_MAIL).with(t(cm::CLIENT_ID, "c5"));
    // No Mime breaks SendMail-request.xsd: 103.
    assert_eq!(e.cmd("SendMail", &empty).await.xml().text_of(cm::STATUS), Some("103"));
    // 12.x style: raw message body.
    let mut req = Env::post_req("bob@example.com", "SendMail&SaveInSent=T", "12.1", "DEV1", None);
    *req.body_mut() = Body::from("From: bob@example.com\r\nTo: alice@example.com\r\nSubject: legacy\r\n\r\nz\r\n");
    req.headers_mut().insert(header::CONTENT_TYPE, "message/rfc822".parse().unwrap());
    let r = e.send(req).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(e.store.items(e.alice, inbox.id).await.unwrap().len(), 3);
}

/// The lab's ActiveSync: the From of the MIME is dropped when there is a Sender header, which then is who the message
/// is from. So a Sender naming another user is refused, and one naming the user sends as the user.
#[tokio::test]
async fn sendmail_takes_the_sender_header_as_the_from_and_checks_it() {
    let e = env().await;
    let inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
    let mail = |head: &str| format!("{head}To: alice@example.com\r\nSubject: s\r\n\r\nx\r\n");
    let forged = mail("From: bob@example.com\r\nSender: alice@example.com\r\n");
    assert_eq!(e.cmd("SendMail", &send_mail("f1", &forged, false)).await.xml().text_of(cm::STATUS), Some("120"));
    assert!(e.store.items(e.alice, inbox.id).await.unwrap().is_empty());
    let own = mail("From: alice@example.com\r\nSender: bob@example.com\r\n");
    assert!(e.cmd("SendMail", &send_mail("f2", &own, false)).await.body.is_empty());
    let got = e.store.items(e.alice, inbox.id).await.unwrap();
    let raw = String::from_utf8(e.store.item_content(&got[0]).await.unwrap()).unwrap();
    assert!(raw.contains("From: Bob <bob@example.com>") && !raw.contains("Sender:"), "{raw}");
    // Only alice may write to herself: her name in a Sender header does not let bob in, over ActiveSync either.
    e.store.set_attr(e.alice, ex_store::attrs::ACCEPT_SENDERS, &format!("account:{}", e.alice), ex_store::Source::Local).await.unwrap();
    assert_eq!(e.cmd("SendMail", &send_mail("f3", &forged, false)).await.xml().text_of(cm::STATUS), Some("120"));
    assert!(e.cmd("SendMail", &send_mail("f4", &own, false)).await.body.is_empty(), "accepted, then refused by the categorizer");
    let now = e.store.items(e.alice, inbox.id).await.unwrap();
    assert_eq!(now.len(), 1, "no second delivery");
}

#[tokio::test]
async fn smart_reply_and_forward_quote_the_original() {
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let orig = e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    prime(&e, &inbox_id, vec![]).await;

    let source = Element::new(cm::SOURCE).with(t(cm::FOLDER_ID, &inbox_id)).with(t(cm::ITEM_ID, format!("{inbox_id}:1")));
    let mime = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: RE: With attachment\r\nContent-Type: text/plain\r\n\r\nMy answer\r\n";
    let reply = Element::new(cm::SMART_REPLY).with(t(cm::CLIENT_ID, "r1")).with(source.clone()).with(Element::new(cm::SAVE_IN_SENT_ITEMS)).with(Element::opaque(cm::MIME, mime));
    let r = e.cmd("SmartReply", &reply).await;
    assert!(r.body.is_empty(), "{:?}", r.body);
    let alice_inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
    let got = e.store.items(e.alice, alice_inbox.id).await.unwrap();
    let text = String::from_utf8_lossy(&e.store.item_content(&got[0]).await.unwrap()).to_string();
    let parsed = mail_text(&e, got[0].clone()).await;
    // Lab: the client's text, an empty line and the original; Exchange adds no header block.
    assert_eq!(parsed.trim_end(), "My answer\r\n\r\nSee attached", "{text}");
    assert!(text.contains("In-Reply-To: <2@example.com>"));
    // The original is marked answered.
    assert!(e.store.item(e.bob, orig.id).await.unwrap().flags.contains(Flags::ANSWERED));

    let fwd = Element::new(cm::SMART_FORWARD).with(t(cm::CLIENT_ID, "f1")).with(source).with(Element::opaque(cm::MIME, mime.replace("RE:", "FW:")));
    assert!(e.cmd("SmartForward", &fwd).await.body.is_empty());
    let got = e.store.items(e.alice, alice_inbox.id).await.unwrap();
    assert_eq!(got.len(), 2);
    let raw = e.store.item_content(&got[1]).await.unwrap();
    let msg = mail_parser::MessageParser::new().parse(&raw).unwrap();
    assert_eq!(msg.attachments().count(), 1, "forward carries the original attachment");
    assert_eq!(msg.attachments().next().unwrap().decoded().as_ref(), b"Hello world");
    assert!(e.store.item(e.bob, orig.id).await.unwrap().flags.contains(Flags::FORWARDED));

    // Unknown source item -> 150.
    let bad = Element::new(cm::SMART_REPLY).with(t(cm::CLIENT_ID, "r2")).with(Element::new(cm::SOURCE).with(t(cm::FOLDER_ID, &inbox_id)).with(t(cm::ITEM_ID, format!("{inbox_id}:77")))).with(Element::opaque(cm::MIME, mime));
    assert_eq!(e.cmd("SmartReply", &bad).await.xml().text_of(cm::STATUS), Some("150"));
}

#[tokio::test]
async fn smart_reply_and_forward_keep_the_layout_and_the_pictures_of_the_original() {
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let original = "From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: RE: Rich\r\nMessage-ID: <2@example.com>\r\nReferences: <1@example.com>\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\nContent-Type: multipart/related; boundary=r\r\n\r\n--r\r\nContent-Type: text/html; charset=iso-8859-1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n\
        <html><head><style>p{color:red}</style></head><body bgcolor=3D\"#ffffee\"><p>caf=E9</p><img src=3D\"cid:logo@x\"><script>x()</script></body></html>\r\n--r\r\n\
        Content-Type: image/png; name=logo.png\r\nContent-ID: <logo@x>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw==\r\n--r--\r\n--m\r\n\
        Content-Type: application/pdf; name=a.pdf\r\nContent-Disposition: attachment; filename=a.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERg==\r\n--m--\r\n";
    e.store.append_message(e.bob, inbox.id, original.as_bytes(), Flags::default(), &[], None).await.unwrap();
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    prime(&e, &inbox_id, vec![]).await;
    let source = Element::new(cm::SOURCE).with(t(cm::FOLDER_ID, &inbox_id)).with(t(cm::ITEM_ID, format!("{inbox_id}:1")));
    let plain = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: RE: Rich\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nMy <answer> \u{e9}\r\n".to_owned();
    let html = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: RE: Rich\r\nMIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=c\r\n\r\n--c\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
        <html><head><style>b{color:blue}</style></head><body><b>Mine</b><img src=\"cid:photo@y\"></body></html>\r\n--c\r\nContent-Type: image/jpeg; name=p.jpg\r\nContent-ID: <photo@y>\r\nContent-Disposition: inline\r\n\
        Content-Transfer-Encoding: base64\r\n\r\n/9j/\r\n--c--\r\n".to_owned();
    let alice_inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
    for (n, (tag, cmd, mime, replace)) in [(cm::SMART_REPLY, "SmartReply", &plain, false), (cm::SMART_REPLY, "SmartReply", &html, false), (cm::SMART_FORWARD, "SmartForward", &html, false), (cm::SMART_FORWARD, "SmartForward", &html, true)].into_iter().enumerate() {
        let mut req = Element::new(tag).with(t(cm::CLIENT_ID, format!("c{n}"))).with(source.clone());
        if replace {
            req.push(Element::new(cm::REPLACE_MIME));
        }
        assert!(e.cmd(cmd, &req.with(Element::opaque(cm::MIME, mime.as_str()))).await.body.is_empty(), "{n}");
        let items = e.store.items(e.alice, alice_inbox.id).await.unwrap();
        assert_eq!(items.len(), n + 1);
        let raw = e.store.item_content(&items[n]).await.unwrap();
        let shown = String::from_utf8_lossy(&raw).into_owned();
        let m = mail_parser::MessageParser::new().parse(&raw).unwrap();
        let body = m.body_html(0).unwrap().into_owned();
        assert!(shown.contains("In-Reply-To: <2@example.com>") && shown.contains("References: <1@example.com>,<2@example.com>") && shown.contains("Thread-Topic: Rich"), "{n} {shown}");
        let parts: Vec<(String, String)> = m.parts().filter(|p| p.content_type().is_some_and(|c| matches!(c.ctype(), "image" | "application"))).map(|p| (p.content_id().unwrap_or_default().to_owned(), p.content_type().unwrap().subtype().unwrap().to_owned())).collect();
        let parts: Vec<&str> = parts.iter().map(|p| p.1.as_str()).collect();
        if replace {
            assert!(!body.contains("caf") && body.contains("Mine"), "{body}");
            assert_eq!(parts, ["jpeg"], "{shown}");
            continue;
        }
        assert!(body.contains("<body bgcolor=\"#ffffee\">") && body.contains("p{color:red}") && body.contains("<p>caf\u{e9}</p>") && body.contains("cid:logo@x") && !body.contains("x()"), "{n} {body}");
        let text = m.body_text(0).unwrap().into_owned();
        match n {
            0 => {
                assert!(body.contains("font-family:Tahoma; color:black\">My &lt;answer&gt; \u{e9}"), "{body}");
                assert!(text.starts_with("My <answer> \u{e9}\r\n\r\n") && text.contains("caf\u{e9}"), "{text}");
                assert_eq!(parts, ["png"], "a reply has the pictures only");
                assert!(shown.contains("multipart/related") && !shown.contains("multipart/mixed"), "{shown}");
            }
            1 => {
                assert!(body.find("b{color:blue}") < body.find("<b>Mine</b>") && body.find("<b>Mine</b>") < body.find("<p>caf"), "{body}");
                assert!(text.starts_with("Mine") && text.contains("caf\u{e9}"), "{text}");
                assert_eq!(parts, ["jpeg", "png"]);
            }
            _ => assert_eq!(parts, ["jpeg", "png", "pdf"], "{shown}"),
        }
    }
}

#[tokio::test]
async fn smart_reply_and_forward_record_the_verb_and_sync_reports_it() {
    use ex_wbxml::tags::email2 as em2;
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let orig = e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let (key, _) = prime(&e, &inbox_id, vec![]).await;
    assert!(e.store.last_verb(e.bob, orig.id).await.unwrap().is_none());

    let source = Element::new(cm::SOURCE).with(t(cm::FOLDER_ID, &inbox_id)).with(t(cm::ITEM_ID, format!("{inbox_id}:1")));
    let mime = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: RE: With attachment\r\nContent-Type: text/plain\r\n\r\nMy answer\r\n";
    let reply = Element::new(cm::SMART_REPLY).with(t(cm::CLIENT_ID, "r1")).with(source.clone()).with(Element::opaque(cm::MIME, mime));
    assert!(e.cmd("SmartReply", &reply).await.body.is_empty());
    let (verb, at) = e.store.last_verb(e.bob, orig.id).await.unwrap().expect("verb recorded");
    assert_eq!(verb, 102);
    assert!(at.is_some());

    // The next Sync reports the original with the verb and its time (14.0 and later).
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    let c = first_coll(&r);
    let ad = c.find(a::COMMANDS).unwrap().find(a::CHANGE).expect("a Change").find(a::APPLICATION_DATA).unwrap();
    assert_eq!(ad.text_of(em2::LAST_VERB_EXECUTED), Some("1"));
    assert!(ad.text_of(em2::LAST_VERB_EXECUTION_TIME).is_some_and(|s| s.ends_with(".000Z")), "{ad:?}");
    let key = key_of(c);

    let fwd = Element::new(cm::SMART_FORWARD).with(t(cm::CLIENT_ID, "f1")).with(source).with(Element::opaque(cm::MIME, mime.replace("RE:", "FW:")));
    assert!(e.cmd("SmartForward", &fwd).await.body.is_empty());
    assert_eq!(e.store.last_verb(e.bob, orig.id).await.unwrap().unwrap().0, 104);
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    let ad = first_coll(&r).find(a::COMMANDS).unwrap().find(a::CHANGE).unwrap().find(a::APPLICATION_DATA).unwrap();
    assert_eq!(ad.text_of(em2::LAST_VERB_EXECUTED), Some("3"));
}

/// A Drafts save over the StorageShutoff limit throws `QuotaExceededException`, which `AirSyncUtility` answers with
/// HTTP 507 / MailboxQuotaExceeded (113) (Sync Add / Change, SmartReply, SmartForward); `SendMailBase.SendMessage` turns the
/// send-time quota (ProhibitSend) into 507 / SendQuotaExceeded (115).
#[tokio::test]
async fn quota_refuses_saves_and_sends() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let orig = e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let (cid, inbox_id) = (ids["Contacts"].clone(), ids["Inbox"].clone());
    let (ckey, _) = prime(&e, &cid, vec![]).await;
    prime(&e, &inbox_id, vec![]).await;

    // Over ProhibitSend only: saves are fine, sending is refused with 115.
    let st = &e.store;
    st.set_attr(e.bob, "quota.use_database_defaults", "false", ex_store::Source::Local).await.unwrap();
    st.set_attr(e.bob, "quota.prohibit_send", "10", ex_store::Source::Local).await.unwrap();
    let add = |id: &str| {
        Element::new(a::COMMANDS).with(Element::new(a::ADD).with(t(a::CLIENT_ID, id)).with(Element::new(a::APPLICATION_DATA).with(t(co::FIRST_NAME, "Bo")).with(t(co::LAST_NAME, "Chan"))))
    };
    let r = e.cmd("Sync", &sync_req(vec![coll(&ckey, &cid, vec![t(a::GET_CHANGES, 1), add("c1")])])).await;
    assert_eq!(r.status, StatusCode::OK, "ProhibitSend does not stop saving");
    let key = key_of(first_coll(&r.xml()));
    let mime = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: x\r\n\r\ny\r\n";
    let r = e.cmd("SendMail", &send_mail("q1", mime, false)).await;
    assert_eq!(r.xml().text_of(cm::STATUS), Some("115"));

    // Over ProhibitSendReceive: Sync Add and the Drafts save of SmartReply give 507.
    st.set_attr(e.bob, "quota.prohibit_send_receive", "10", ex_store::Source::Local).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &cid, vec![t(a::GET_CHANGES, 1), add("c2")])])).await;
    assert_eq!(r.xml().text_of(a::STATUS), Some("113"));
    let source = Element::new(cm::SOURCE).with(t(cm::FOLDER_ID, &inbox_id)).with(t(cm::ITEM_ID, format!("{inbox_id}:1")));
    let reply = Element::new(cm::SMART_REPLY).with(t(cm::CLIENT_ID, "r1")).with(source).with(Element::opaque(cm::MIME, mime));
    let r = e.cmd("SmartReply", &reply).await;
    assert_eq!(r.xml().text_of(cm::STATUS), Some("113"));
    let alice_inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
    assert!(e.store.items(e.alice, alice_inbox.id).await.unwrap().is_empty(), "nothing was sent");
    assert!(e.store.last_verb(e.bob, orig.id).await.unwrap().is_none());
}

#[tokio::test]
async fn quota_refuses_only_a_growing_change_of_a_non_mail_item() {
    let e = env().await;
    let cid = folder_ids(&e).await["Contacts"].clone();
    let contacts = e.store.folder_by_role(e.bob, FolderRole::Contacts).await.unwrap();
    let item = e
        .store
        .create_item(
            e.bob,
            contacts.id,
            ex_store::NewItem {
                item_class: "IPM.Contact".into(),
                subject: "Ann Lee".into(),
                props: serde_json::json!({"anniversary": null, "birthday": null, "given_name": "Ann", "surname": "Lee"}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // The mailbox size counts messages: a stored message puts it over the 10 byte limit set below.
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let (key, c) = prime(&e, &cid, vec![]).await;
    let sid = c.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
    let st = &e.store;
    st.set_attr(e.bob, "quota.use_database_defaults", "false", ex_store::Source::Local).await.unwrap();
    st.set_attr(e.bob, "quota.prohibit_send_receive", "10", ex_store::Source::Local).await.unwrap();
    let change = |first: &str, last: &str| {
        Element::new(a::COMMANDS).with(
            Element::new(a::CHANGE)
                .with(t(a::SERVER_ID, &sid))
                .with(Element::new(a::APPLICATION_DATA).with(t(co::FIRST_NAME, first)).with(t(co::LAST_NAME, last))),
        )
    };
    // Grows: refused for the whole request.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &cid, vec![t(a::GET_CHANGES, 0), change("Annabelle Maria", "Lee-Wong")])])).await;
    assert_eq!(r.xml().text_of(a::STATUS), Some("113"));
    assert_eq!(e.store.item(e.bob, item.id).await.unwrap().props["given_name"], "Ann");
    // Shrinks: saved although the mailbox is over the limit.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &cid, vec![t(a::GET_CHANGES, 0), change("A", "L")])])).await;
    assert_eq!(r.status, StatusCode::OK);
    let r = r.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("1"));
    assert_ne!(key_of(first_coll(&r)), "0");
    assert_eq!(e.store.item(e.bob, item.id).await.unwrap().props["given_name"], "A");
}

async fn mail_text(e: &Env, item: ex_store::Item) -> String {
    let raw = e.store.item_content(&item).await.unwrap();
    let msg = mail_parser::MessageParser::new().parse(&raw).unwrap();
    msg.body_text(0).unwrap().into_owned()
}

// ---------------------------------------------------------------------- Contacts, Calendar

#[tokio::test]
async fn contacts_and_calendar_sync() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let (cid, cal_id) = (ids["Contacts"].clone(), ids["Calendar"].clone());

    // Contacts: server-created item arrives, a client Add is stored and answered with a ServerId.
    let contacts = e.store.folder_by_role(e.bob, FolderRole::Contacts).await.unwrap();
    e.store
        .create_item(
            e.bob,
            contacts.id,
            ex_store::NewItem {
                item_class: "IPM.Contact".into(),
                subject: "Ann Lee".into(),
                props: serde_json::json!({"given_name": "Ann", "surname": "Lee", "emails": {"EmailAddress1": "ann@example.com"}}),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (key, c) = prime(&e, &cid, vec![]).await;
    let ad = c.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().find(a::APPLICATION_DATA).unwrap();
    assert_eq!(ad.text_of(co::FIRST_NAME), Some("Ann"));
    assert_eq!(ad.text_of(co::EMAIL1_ADDRESS), Some("\"ann@example.com\" <ann@example.com>"));

    let add = Element::new(a::COMMANDS).with(
        Element::new(a::ADD).with(t(a::CLIENT_ID, "cc1")).with(
            Element::new(a::APPLICATION_DATA).with(t(co::FIRST_NAME, "Bo")).with(t(co::LAST_NAME, "Chan")).with(t(co::MOBILE_PHONE_NUMBER, "555-0100")),
        ),
    );
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &cid, vec![t(a::GET_CHANGES, 1), add.clone()])])).await.xml();
    let c = first_coll(&r);
    let resp = c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap();
    assert_eq!(resp.text_of(a::CLIENT_ID), Some("cc1"));
    assert_eq!(resp.text_of(a::STATUS), Some("1"));
    let sid = resp.text_of(a::SERVER_ID).unwrap().to_owned();
    assert!(sid.starts_with(&format!("{cid}:")));
    assert!(!c.has(a::COMMANDS), "own add is not echoed");
    let items = e.store.items(e.bob, contacts.id).await.unwrap();
    let mine = items.iter().find(|i| i.subject == "Bo Chan").unwrap();
    assert_eq!(mine.props["phones"]["MobilePhone"], "555-0100");
    // A replay of the same Add with the previous key does not duplicate.
    e.cmd("Sync", &sync_req(vec![coll(&key, &cid, vec![add])])).await.xml();
    assert_eq!(e.store.items(e.bob, contacts.id).await.unwrap().len(), 2);

    // Calendar: a client appointment is stored with ISO times and comes back in EAS format.
    let (ckey, _) = prime(&e, &cal_id, vec![]).await;
    let add = Element::new(a::COMMANDS).with(
        Element::new(a::ADD).with(t(a::CLIENT_ID, "ev1")).with(
            Element::new(a::APPLICATION_DATA)
                .with(t(cal::SUBJECT, "Lunch"))
                .with(t(cal::START_TIME, "20261204T120000Z"))
                .with(t(cal::END_TIME, "20261204T130000Z"))
                .with(t(cal::LOCATION, "Cafe"))
                .with(t(cal::ALL_DAY_EVENT, 0))
                .with(Element::new(ab::BODY).with(t(ab::TYPE, 1)).with(t(ab::DATA, "bring cash"))),
        ),
    );
    let r = e.cmd("Sync", &sync_req(vec![coll(&ckey, &cal_id, vec![add])])).await.xml();
    let c = first_coll(&r);
    assert_eq!(c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::STATUS), Some("1"));
    let calendar = e.store.folder_by_role(e.bob, FolderRole::Calendar).await.unwrap();
    let ev = e.store.items(e.bob, calendar.id).await.unwrap().remove(0);
    assert_eq!(ev.item_class, "IPM.Appointment");
    assert_eq!(ev.props["start"], "2026-12-04T12:00:00Z");
    // A fresh device sees it.
    let r = e.send(Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV3", Some(&foldersync("0")))).await.xml();
    let cal3 = folder_map(&r)["Calendar"].clone();
    let post = |body: Element| Env::post_req("bob@example.com", "Sync", "14.1", "DEV3", Some(&body));
    let r = e.send(post(sync_req(vec![coll(0, &cal3, vec![])]))).await.xml();
    let k = key_of(first_coll(&r));
    let r = e.send(post(sync_req(vec![coll(&k, &cal3, vec![t(a::GET_CHANGES, 1)])]))).await.xml();
    let ad = first_coll(&r).find(a::COMMANDS).unwrap().find(a::ADD).unwrap().find(a::APPLICATION_DATA).unwrap();
    assert_eq!(ad.text_of(cal::SUBJECT), Some("Lunch"));
    assert_eq!(ad.text_of(cal::START_TIME), Some("20261204T120000Z"));
    assert_eq!(ad.text_of(cal::LOCATION), Some("Cafe"));
    // Exchange (lab): without a BodyPreference a body is announced as Truncated with its size and no data.
    let body = ad.find(ab::BODY).unwrap();
    assert_eq!((body.text_of(ab::TRUNCATED), body.text_of(ab::DATA)), (Some("1"), None));
}

/// Sends one Sync command for the calendar collection (16.1) and moves `key` on.
async fn one_cmd(e: &Env, key: &mut String, coll_id: &str, cmd: Element) -> Element {
    let body = sync_req(vec![coll(&*key, coll_id, vec![t(a::GET_CHANGES, 0), Element::new(a::COMMANDS).with(cmd)])]);
    let r = e.cmd_v("16.1", "Sync", &body).await.xml();
    *key = key_of(first_coll(&r));
    r
}

/// 16.x: a Change or Delete with `AirSyncBase:InstanceId` acts on that one occurrence, never on the series. The
/// requests are the ones Thunderbird/TbSync sent (a weekly Pacific-time series, then one occurrence deleted and one
/// moved); the lab accepted both and kept the series.
#[tokio::test]
async fn sync_instance_id_changes_and_deletes_one_occurrence() {
    let e = env().await;
    let cal_id = folder_ids(&e).await["Calendar"].clone();
    let r = e.cmd_v("16.1", "Sync", &sync_req(vec![coll(0, &cal_id, vec![])])).await.xml();
    let key = key_of(first_coll(&r));
    // TimeZone: Pacific Standard Time as the client encodes it.
    const PACIFIC: &str = "4AEAAFAAYQBjAGkAZgBpAGMAIABTAHQAYQBuAGQAYQByAGQAIABUAGkAbQBlAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAsAAAABAAIAAAAAAAAAAAAAAFAAYQBjAGkAZgBpAGMAIABTAHQAYQBuAGQAYQByAGQAIABUAGkAbQBlAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMAAAACAAIAAAAAAAAAxP///w==";
    let add = Element::new(a::COMMANDS).with(
        Element::new(a::ADD).with(t(a::CLIENT_ID, "s1")).with(
            Element::new(a::APPLICATION_DATA)
                .with(t(cal::TIME_ZONE, PACIFIC))
                .with(t(cal::ALL_DAY_EVENT, 0))
                .with(t(cal::BUSY_STATUS, 2))
                .with(t(cal::END_TIME, "20270104T183000Z"))
                .with(Element::new(ab::LOCATION).with(t(ab::DISPLAY_NAME, "Room 4")))
                .with(t(cal::SENSITIVITY, 0))
                .with(t(cal::SUBJECT, "weekly review"))
                .with(t(cal::START_TIME, "20270104T180000Z"))
                .with(t(cal::MEETING_STATUS, 0))
                .with(Element::new(cal::RECURRENCE).with(t(cal::TYPE, 1)).with(t(cal::DAY_OF_WEEK, 2)).with(t(cal::INTERVAL, 1)).with(t(cal::OCCURRENCES, 6))),
        ),
    );
    let r = e.cmd_v("16.1", "Sync", &sync_req(vec![coll(&key, &cal_id, vec![add])])).await.xml();
    let c = first_coll(&r);
    let sid = c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
    let mut key = key_of(c);
    let calendar = e.store.folder_by_role(e.bob, FolderRole::Calendar).await.unwrap();
    let series = || async { e.store.items(e.bob, calendar.id).await.unwrap() };

    let status_of = |r: &Element, tag| first_coll(r).find(a::RESPONSES).and_then(|x| x.find(tag)).and_then(|x| x.text_of(a::STATUS)).map(str::to_owned);

    // Delete Jan 18: only that occurrence goes.
    let r = one_cmd(&e, &mut key, &cal_id, Element::new(a::DELETE).with(t(a::SERVER_ID, &sid)).with(t(ab::INSTANCE_ID, "20270118T180000Z"))).await;
    assert_eq!(status_of(&r, a::DELETE), None, "success has no response entry");
    let items = series().await;
    assert_eq!(items.len(), 1, "the series stays");
    let c = ex_pim::CalendarItem::from_props(&items[0].props);
    assert_eq!(c.deleted_occurrences.len(), 1);
    assert_eq!(c.deleted_occurrences[0].to_rfc3339(), "2027-01-18T18:00:00+00:00");

    // Change Jan 11: moved to 14:00-15:00 Pacific, own subject and location.
    let change = Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(t(ab::INSTANCE_ID, "20270111T180000Z")).with(
        Element::new(a::APPLICATION_DATA)
            .with(t(cal::ALL_DAY_EVENT, 0))
            .with(t(cal::BUSY_STATUS, 2))
            .with(t(cal::END_TIME, "20270111T230000Z"))
            .with(Element::new(ab::LOCATION).with(t(ab::DISPLAY_NAME, "Room 9")))
            .with(Element::new(cal::REMINDER))
            .with(t(cal::SENSITIVITY, 0))
            .with(t(cal::SUBJECT, "weekly review (moved)"))
            .with(t(cal::START_TIME, "20270111T220000Z")),
    );
    let r = one_cmd(&e, &mut key, &cal_id, change).await;
    assert_eq!(status_of(&r, a::CHANGE), None);
    let c = ex_pim::CalendarItem::from_props(&series().await[0].props);
    assert_eq!(c.subject, "weekly review", "the series keeps its subject");
    let x = c.exceptions.iter().find(|x| x.original_start.map(|d| d.to_rfc3339()).as_deref() == Some("2027-01-11T18:00:00+00:00")).expect("exception");
    assert_eq!(x.subject, "weekly review (moved)");
    assert_eq!(x.location, "Room 9");
    assert_eq!(x.start.unwrap().to_rfc3339(), "2027-01-11T22:00:00+00:00");

    // No occurrence at that instant (a Tuesday), or one already deleted: 8.
    let r = one_cmd(&e, &mut key, &cal_id, Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(t(ab::INSTANCE_ID, "20270112T180000Z")).with(Element::new(a::APPLICATION_DATA).with(t(cal::SUBJECT, "x")))).await;
    assert_eq!(status_of(&r, a::CHANGE).as_deref(), Some("8"));
    let r = one_cmd(&e, &mut key, &cal_id, Element::new(a::DELETE).with(t(a::SERVER_ID, &sid)).with(t(ab::INSTANCE_ID, "20270118T180000Z"))).await;
    assert_eq!(status_of(&r, a::DELETE).as_deref(), Some("8"));

    // Deleting every remaining occurrence: the last one is refused with 13 and the series stays.
    for day in ["20270104", "20270111", "20270125", "20270201"] {
        let r = one_cmd(&e, &mut key, &cal_id, Element::new(a::DELETE).with(t(a::SERVER_ID, &sid)).with(t(ab::INSTANCE_ID, format!("{day}T180000Z")))).await;
        assert_eq!(status_of(&r, a::DELETE), None, "{day}");
    }
    let r = one_cmd(&e, &mut key, &cal_id, Element::new(a::DELETE).with(t(a::SERVER_ID, &sid)).with(t(ab::INSTANCE_ID, "20270208T180000Z"))).await;
    assert_eq!(status_of(&r, a::DELETE).as_deref(), Some("13"));
    assert_eq!(series().await.len(), 1);

    // An InstanceId that is not yyyyMMddTHHmmssZ fails the whole request: InvalidDateTime (104), which Exchange
    // writes into the body for 16.x (AirSyncResponse.SetErrorResponse), with nothing applied.
    let body = sync_req(vec![coll(&key, &cal_id, vec![Element::new(a::COMMANDS).with(Element::new(a::DELETE).with(t(a::SERVER_ID, &sid)).with(t(ab::INSTANCE_ID, "2027-02-08T18:00:00.000Z")))])]);
    let r = e.cmd_v("16.1", "Sync", &body).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("104"));
    assert!(!r.has(a::COLLECTIONS));
}

#[tokio::test]
async fn accounts_are_isolated() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    // Alice uses the same device id and the same short folder id; she must see only her own mailbox.
    let req = Env::post_req("alice@example.com", "FolderSync", "14.1", "DEV1", Some(&foldersync("0")));
    let r = e.send(req).await.xml();
    let alice_inbox = folder_map(&r)["Inbox"].clone();
    let _ = ids;
    let post = |b: Element| Env::post_req("alice@example.com", "Sync", "14.1", "DEV1", Some(&b));
    let r = e.send(post(sync_req(vec![coll(0, &alice_inbox, vec![])]))).await.xml();
    let k = key_of(first_coll(&r));
    let r = e.send(post(sync_req(vec![coll(&k, &alice_inbox, vec![t(a::GET_CHANGES, 1)])]))).await;
    assert!(r.body.is_empty(), "nothing new is an empty answer");
    // Wrong password -> 401.
    let mut req = Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV1", Some(&foldersync("0")));
    req.headers_mut().insert(header::AUTHORIZATION, format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.com:wrong")).parse().unwrap());
    assert_eq!(e.send(req).await.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn resolve_recipients_and_stubs() {
    use ex_wbxml::tags::{meetingresponse as mr, resolverecipients as rr, search as se2};
    let e = env().await;
    let req = Element::new(rr::RESOLVE_RECIPIENTS).with(t(rr::TO, "alice@example.com")).with(t(rr::TO, "nobody@example.com"));
    let r = e.cmd("ResolveRecipients", &req).await.xml();
    let resp: Vec<&Element> = r.find_all(rr::RESPONSE).collect();
    assert_eq!(resp[0].text_of(rr::STATUS), Some("1"));
    assert_eq!(resp[0].find(rr::RECIPIENT).unwrap().text_of(rr::DISPLAY_NAME), Some("Alice"));
    assert_eq!(resp[1].text_of(rr::STATUS), Some("4"));
    // Search without a Store is the validation reply.
    let r = e.cmd("Search", &Element::new(se2::SEARCH)).await.xml();
    assert_eq!(r.path(&[se2::RESPONSE, se2::STORE, se2::STATUS]).and_then(|s| s.as_str()), Some("2"));
    // A request id that names no item is InvalidMeetingRequest.
    let mreq = Element::new(mr::MEETING_RESPONSE).with(Element::new(mr::REQUEST).with(t(mr::USER_RESPONSE, 1)).with(t(mr::COLLECTION_ID, "1")).with(t(mr::REQUEST_ID, "1:1")));
    let r = e.cmd("MeetingResponse", &mreq).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::REQUEST_ID), Some("1:1"));
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("2"));
}

// ---------------------------------------------------------------------- created_modseq, hidden folders

fn cmd_kinds(c: &Element) -> Vec<(&'static str, String)> {
    let Some(cmds) = c.find(a::COMMANDS) else { return vec![] };
    cmds.children
        .iter()
        .map(|x| {
            let k = if x.tag == a::ADD {
                "Add"
            } else if x.tag == a::CHANGE {
                "Change"
            } else {
                "Delete"
            };
            (k, x.text_of(a::SERVER_ID).unwrap_or("").to_owned())
        })
        .collect()
}

#[tokio::test]
async fn items_moved_between_folders_are_added_then_changed() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let (inbox, drafts) = (ids["Inbox"].clone(), ids["Sent Items"].clone());
    let item = {
        let f = e.store.folder_by_role(e.bob, FolderRole::SentItems).await.unwrap();
        e.store.append_message(e.bob, f.id, MSG, Flags::default(), &[], None).await.unwrap()
    };
    let (ikey, c) = prime(&e, &inbox, vec![body_opts()]).await;
    assert!(cmd_kinds(&c).is_empty());
    let (dkey, c) = prime(&e, &drafts, vec![body_opts()]).await;
    assert_eq!(cmd_kinds(&c).len(), 1);
    let drafts_sid = cmd_kinds(&c)[0].1.clone();

    // Move into the inbox: an Add there (the item is old, but new to this folder), a Delete in drafts.
    let inbox_f = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.move_item(e.bob, item.id, inbox_f.id).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&ikey, &inbox, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    let c = first_coll(&r);
    let kinds = cmd_kinds(c);
    assert_eq!(kinds.iter().map(|k| k.0).collect::<Vec<_>>(), vec!["Add"]);
    let inbox_sid = kinds[0].1.clone();
    let ikey = key_of(c);
    let r = e.cmd("Sync", &sync_req(vec![coll(&dkey, &drafts, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r)), vec![("Delete", drafts_sid.clone())]);
    let dkey = key_of(first_coll(&r));

    // A later flag change is a Change under the same ServerId.
    e.store.set_flags(e.bob, item.id, Flags::SEEN, None).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&ikey, &inbox, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r)), vec![("Change", inbox_sid.clone())]);
    let ikey = key_of(first_coll(&r));

    // Moved out and back between two syncs: the client still holds it, so it is a Change, not a second Add.
    let drafts_f = e.store.folder_by_role(e.bob, FolderRole::SentItems).await.unwrap();
    e.store.move_item(e.bob, item.id, drafts_f.id).await.unwrap();
    e.store.move_item(e.bob, item.id, inbox_f.id).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&ikey, &inbox, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r)), vec![("Change", inbox_sid.clone())]);

    // A copy is a brand new item for the client.
    e.store.copy_item(e.bob, item.id, inbox_f.id).await.unwrap();
    let ikey = key_of(first_coll(&r));
    let r = e.cmd("Sync", &sync_req(vec![coll(&ikey, &inbox, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    let kinds = cmd_kinds(first_coll(&r));
    assert_eq!(kinds.iter().map(|k| k.0).collect::<Vec<_>>(), vec!["Add"]);
    assert_ne!(kinds[0].1, inbox_sid);
    let _ = dkey;
}

#[tokio::test]
async fn hidden_folders_are_left_out_and_reported_deleted() {
    let e = env().await;
    let top = e.store.folder_by_role(e.bob, FolderRole::MsgFolderRoot).await.unwrap();
    let f = e.store.create_folder(e.bob, top.id, "Internal", "IPF.Note").await.unwrap();
    e.store.append_message(e.bob, f.id, MSG, Flags::default(), &[], None).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync("0")).await.xml();
    let key = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let map = folder_map(&r);
    let sid = map["Internal"].clone();
    e.store.set_folder_hidden(e.bob, f.id, true).await.unwrap();
    // The client knew the folder: it is deleted for it, and the collection no longer resolves.
    let r = e.cmd("FolderSync", &foldersync(&key)).await.xml();
    let del = r.find(fh::CHANGES).unwrap().find(fh::DELETE).unwrap();
    assert_eq!(del.text_of(fh::SERVER_ID), Some(sid.as_str()));
    let key = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &sid, vec![])])).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("8"));
    // A fresh device never sees it; made visible again it comes back as an Add.
    let again = Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV2", Some(&foldersync("0")));
    assert!(!folder_map(&e.send(again).await.xml()).contains_key("Internal"));
    e.store.set_folder_hidden(e.bob, f.id, false).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key)).await.xml();
    assert_eq!(folder_map(&r).get("Internal"), Some(&sid));
}

#[tokio::test]
async fn oof_is_the_shared_account_setting() {
    let e = env().await;
    let set = Element::new(se::SETTINGS).with(
        Element::new(se::OOF).with(
            Element::new(se::SET)
                .with(t(se::OOF_STATE, 2))
                .with(t(se::START_TIME, "2030-01-01T00:00:00.000Z"))
                .with(t(se::END_TIME, "2030-01-08T00:00:00.000Z"))
                .with(Element::new(se::OOF_MESSAGE).with(Element::new(se::APPLIES_TO_INTERNAL)).with(t(se::ENABLED, 1)).with(t(se::REPLY_MESSAGE, "Inside")).with(t(se::BODY_TYPE, "HTML")))
                .with(Element::new(se::OOF_MESSAGE).with(Element::new(se::APPLIES_TO_EXTERNAL_KNOWN)).with(t(se::ENABLED, 1)).with(t(se::REPLY_MESSAGE, "Outside")).with(t(se::BODY_TYPE, "HTML")))
                .with(Element::new(se::OOF_MESSAGE).with(Element::new(se::APPLIES_TO_EXTERNAL_UNKNOWN)).with(t(se::ENABLED, 0)).with(t(se::REPLY_MESSAGE, "Outside")).with(t(se::BODY_TYPE, "HTML"))),
        ),
    );
    let r = e.cmd("Settings", &set).await.xml();
    assert_eq!(r.find(se::OOF).unwrap().text_of(se::STATUS), Some("1"));
    let oof = ex_pim::Oof::load(&e.store, e.bob).await.unwrap();
    assert_eq!(oof.state, ex_pim::OofState::Scheduled);
    assert_eq!((oof.internal_reply.as_str(), oof.external_reply.as_str()), ("Inside", "Outside"));
    assert_eq!(oof.external_audience, ex_pim::Audience::Known);
    assert_eq!(oof.start.unwrap().to_rfc3339(), "2030-01-01T00:00:00+00:00");
    // Changed through the shared setting (as EWS does), visible here.
    let mut other = oof.clone();
    other.external_audience = ex_pim::Audience::All;
    other.internal_reply = "Elsewhere".into();
    other.save(&e.store, e.bob).await.unwrap();
    let r = e.cmd("Settings", &Element::new(se::SETTINGS).with(Element::new(se::OOF).with(Element::new(se::GET).with(t(se::BODY_TYPE, "HTML"))))).await.xml();
    let get = r.find(se::OOF).unwrap().find(se::GET).unwrap();
    assert_eq!(get.text_of(se::OOF_STATE), Some("2"));
    assert_eq!(get.text_of(se::START_TIME), Some("2030-01-01T00:00:00.000Z"));
    let msgs: Vec<&Element> = get.find_all(se::OOF_MESSAGE).collect();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0].text_of(se::REPLY_MESSAGE), Some("Elsewhere"));
    assert_eq!(msgs[2].text_of(se::ENABLED), Some("1"), "audience All enables unknown external senders");
    assert_eq!(msgs[0].text_of(se::BODY_TYPE), Some("HTML"));
    let get_as = |body: &str| Element::new(se::SETTINGS).with(Element::new(se::OOF).with(Element::new(se::GET).with(t(se::BODY_TYPE, body))));
    let r = e.cmd("Settings", &get_as("Text")).await.xml();
    let m = r.find(se::OOF).unwrap().find(se::GET).unwrap().find(se::OOF_MESSAGE).unwrap();
    assert_eq!((m.text_of(se::BODY_TYPE), m.text_of(se::ENABLED)), (Some("TEXT"), Some("1")));
    assert_eq!(e.cmd("Settings", &get_as("XYZ")).await.xml().find(se::OOF).unwrap().text_of(se::STATUS), Some("2"));
    let r = e.cmd("Settings", &Element::new(se::SETTINGS).with(Element::new(se::OOF).with(Element::new(se::GET)))).await.xml();
    assert_eq!((r.text_of(se::STATUS), r.find(se::OOF).is_some()), (Some("2"), false));
}

#[tokio::test]
async fn out_of_office_answers_activesync_mail() {
    let e = env().await;
    let mut oof = ex_pim::Oof {
        state: ex_pim::OofState::Enabled,
        internal_reply: "Alice is away".into(),
        ..Default::default()
    };
    oof.save(&e.store, e.alice).await.unwrap();
    let mime = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: Question\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nAre you there?\r\n";
    assert!(e.cmd("SendMail", &send_mail("o1", mime, false)).await.body.is_empty());
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let got = e.store.items(e.bob, inbox.id).await.unwrap();
    assert_eq!(got.len(), 1, "one automatic reply");
    assert_eq!(got[0].subject, "Automatic reply: Question");
    let raw = String::from_utf8_lossy(&e.store.item_content(&got[0]).await.unwrap()).into_owned();
    // The reply declares utf-8, which the outbound conversion writes as base64.
    let away = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, b"Alice is away");
    assert!(raw.contains("X-Auto-Response-Suppress: All") && raw.contains("Auto-Submitted: auto-generated") && (raw.contains("Alice is away") || raw.contains(&away[..16])), "{raw}");
    // A second message in the same period is not answered again.
    assert!(e.cmd("SendMail", &send_mail("o2", mime, false)).await.body.is_empty());
    assert_eq!(e.store.items(e.bob, inbox.id).await.unwrap().len(), 1);
}

// ---------------------------------------------------------------------- audit additions

#[tokio::test]
async fn hierarchy_has_the_recipient_cache_folder_from_14_0_and_generic_user_folders() {
    let e = env().await;
    let top = e.store.folder_by_role(e.bob, FolderRole::MsgFolderRoot).await.unwrap();
    // A folder without a container class is the generic type 1, a mail folder 12, an unknown class 18.
    e.store.create_folder(e.bob, top.id, "Plain", "").await.unwrap();
    e.store.create_folder(e.bob, top.id, "Mail", "IPF.Note").await.unwrap();
    e.store.create_folder(e.bob, top.id, "Odd", "IPF.Whatever").await.unwrap();
    let r = e.cmd("FolderSync", &foldersync("0")).await.xml();
    let types: std::collections::HashMap<String, String> = r
        .find(fh::CHANGES)
        .unwrap()
        .find_all(fh::ADD)
        .map(|f| (f.text_of(fh::DISPLAY_NAME).unwrap().to_owned(), f.text_of(fh::TYPE).unwrap().to_owned()))
        .collect();
    assert_eq!((types["Plain"].as_str(), types["Mail"].as_str(), types["Odd"].as_str()), ("1", "12", "18"));
    assert_eq!(types["RecipientInfo"], "19");
    let ri = r.find(fh::CHANGES).unwrap().find_all(fh::ADD).find(|f| f.text_of(fh::TYPE) == Some("19")).unwrap();
    assert_eq!((ri.text_of(fh::SERVER_ID), ri.text_of(fh::PARENT_ID)), (Some("RI"), Some("0")));
    assert_eq!(r.find(fh::CHANGES).unwrap().text_of(fh::COUNT), Some(r.find(fh::CHANGES).unwrap().find_all(fh::ADD).count().to_string().as_str()));
    // 12.1 has no recipient cache, and an incremental sync does not repeat it.
    let r12 = e.send(Env::post_req("bob@example.com", "FolderSync", "12.1", "DEV12", Some(&foldersync("0")))).await.xml();
    assert!(!folder_map(&r12).contains_key("RecipientInfo"));
    let key = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let r = e.cmd("FolderSync", &foldersync(&key)).await.xml();
    assert!(!folder_map(&r).contains_key("RecipientInfo"));
    // The RI collection takes part in Sync with the usual key handshake and no entries.
    let first = e.cmd("Sync", &sync_req(vec![coll(0, "RI", vec![])])).await.xml();
    assert_eq!(first_coll(&first).text_of(a::STATUS), Some("1"));
    let k = key_of(first_coll(&first));
    let second = e.cmd("Sync", &sync_req(vec![coll(&k, "RI", vec![])])).await.xml();
    assert_eq!(first_coll(&second).text_of(a::STATUS), Some("1"));
    assert_ne!(key_of(first_coll(&second)), k);
}

#[tokio::test]
async fn sync_keys_are_random_from_12_1_and_counters_for_12_0() {
    let e = env().await;
    let inbox_id = folder_ids(&e).await["Inbox"].clone();
    let mut keys = Vec::new();
    for _ in 0..4 {
        let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![])])).await.xml();
        keys.push(key_of(first_coll(&r)).parse::<i64>().unwrap());
    }
    assert!(keys.iter().all(|k| *k > 0));
    assert!(keys.windows(2).all(|w| w[1] != w[0] + 1), "random keys are not consecutive: {keys:?}");
    // 12.0 counts.
    let r = e.cmd_v("12.0", "Sync", &sync_req(vec![coll(0, &inbox_id, vec![])])).await.xml();
    let k1: i64 = key_of(first_coll(&r)).parse().unwrap();
    let r = e.cmd_v("12.0", "Sync", &sync_req(vec![coll(k1, &inbox_id, vec![])])).await.xml();
    assert_eq!(key_of(first_coll(&r)).parse::<i64>().unwrap(), k1 + 1);
}

#[tokio::test]
async fn get_item_estimate_statuses() {
    let e = env().await;
    let inbox_id = folder_ids(&e).await["Inbox"].clone();
    let (key, _) = prime(&e, &inbox_id, vec![]).await;
    let est = |key: &str, id: &str| {
        Element::new(ge::GET_ITEM_ESTIMATE)
            .with(Element::new(ge::COLLECTIONS).with(Element::new(ge::COLLECTION).with(t(a::SYNC_KEY, key)).with(t(ge::COLLECTION_ID, id))))
    };
    let status = |r: Element| r.find(ge::RESPONSE).and_then(|x| x.text_of(ge::STATUS)).map(str::to_owned);
    assert_eq!(status(e.cmd("GetItemEstimate", &est(&key, &inbox_id)).await.xml()).as_deref(), Some("1"));
    assert_eq!(status(e.cmd("GetItemEstimate", &est("0", &inbox_id)).await.xml()).as_deref(), Some("3"));
    assert_eq!(status(e.cmd("GetItemEstimate", &est("abc", &inbox_id)).await.xml()).as_deref(), Some("4"));
    assert_eq!(status(e.cmd("GetItemEstimate", &est("12345", &inbox_id)).await.xml()).as_deref(), Some("4"));
    assert_eq!(status(e.cmd("GetItemEstimate", &est("12345", "4242")).await.xml()).as_deref(), Some("2"));
    // Errors carry the collection id and no estimate; no or empty Collections is a validation error (103).
    let r = e.cmd("GetItemEstimate", &est("0", &inbox_id)).await.xml();
    assert_eq!(r.path(&[ge::RESPONSE, ge::COLLECTION, ge::COLLECTION_ID]).and_then(|c| c.as_str()), Some(inbox_id.as_str()));
    for root in [Element::new(ge::GET_ITEM_ESTIMATE), Element::new(ge::GET_ITEM_ESTIMATE).with(Element::new(ge::COLLECTIONS))] {
        assert_eq!(status(e.cmd("GetItemEstimate", &root).await.xml()).as_deref(), Some("103"));
    }
}

// Lab (14.1 and 16.1): two Options in one
// Collection answer `<GetItemEstimate><Status>4</Status></GetItemEstimate>` and nothing else.
#[tokio::test]
async fn get_item_estimate_options_errors_fail_the_command_with_status_4() {
    let e = env().await;
    let inbox_id = folder_ids(&e).await["Inbox"].clone();
    let (key, _) = prime(&e, &inbox_id, vec![]).await;
    let est = |options: Vec<Element>| {
        Element::new(ge::GET_ITEM_ESTIMATE).with(Element::new(ge::COLLECTIONS).with(
            Element::new(ge::COLLECTION).with(t(a::SYNC_KEY, &key)).with(t(ge::COLLECTION_ID, &inbox_id)).with_all(options),
        ))
    };
    let opt = |class: Option<&str>| {
        let mut o = Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, 1));
        if let Some(c) = class {
            o.push(t(a::CLASS, c));
        }
        o
    };
    for options in [vec![opt(None), opt(Some("Email"))], vec![opt(None), opt(None)], vec![opt(Some("Email")), opt(Some("Email"))], vec![opt(Some("Calendar"))]] {
        let r = e.cmd("GetItemEstimate", &est(options)).await.xml();
        assert_eq!((r.text_of(ge::STATUS), r.has(ge::RESPONSE)), (Some("4"), false));
    }
    // One Options, with the folder's class or none, is fine.
    for options in [vec![opt(None)], vec![opt(Some("Email"))]] {
        let r = e.cmd("GetItemEstimate", &est(options)).await.xml();
        assert_eq!((r.has(ge::STATUS), r.find(ge::RESPONSE).and_then(|x| x.text_of(ge::STATUS))), (false, Some("1")));
    }
}

// Lab (12.1, 14.0, 14.1,
// 16.1, analysis/live/eas-sync-options.txt): the checks fail the whole request with `<Sync><Status>4</Status></Sync>`,
// run for every sync key (0, a wrong one) and before the key is verified, and are skipped for Drafts before 16.0.
fn sync_opt(class: Option<&str>, extra: Vec<Element>) -> Element {
    let mut o = Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, 0));
    if let Some(c) = class {
        o.push(t(a::CLASS, c));
    }
    o.with_all(extra)
}

/// The Options of the iPhone and Outlook for iOS (the 16.1 ones add BodyPartPreference).
fn mobile_opt(class: Option<&str>, v16: bool) -> Element {
    let mut extra = vec![
        t(a::MIME_SUPPORT, 2),
        Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 2)).with(t(ab::TRUNCATION_SIZE, 51200)).with(t(ab::ALL_OR_NONE, 0)),
        t(ex_wbxml::tags::rightsmanagement::RIGHTS_MANAGEMENT_SUPPORT, 1),
    ];
    if v16 {
        extra.insert(2, Element::new(ab::BODY_PART_PREFERENCE).with(t(ab::TYPE, 2)).with(t(ab::TRUNCATION_SIZE, 51200)));
    }
    sync_opt(class, extra)
}

/// `Sync` of one collection with the given key and Options at `version`; returns (Sync/Status, collection Status).
async fn sync_with_options(e: &Env, version: &str, id: &str, key: &str, options: Vec<Element>) -> (Option<String>, Option<String>) {
    let r = e.cmd_v(version, "Sync", &sync_req(vec![coll(key, id, options)])).await;
    if r.body.is_empty() {
        return (None, None);
    }
    let r = r.xml();
    let c = r.find(a::COLLECTIONS).and_then(|c| c.find(a::COLLECTION)).and_then(|c| c.text_of(a::STATUS)).map(str::to_owned);
    (r.text_of(a::STATUS).map(str::to_owned), c)
}

async fn key_zero(e: &Env, version: &str, id: &str) -> String {
    let r = e.cmd_v(version, "Sync", &sync_req(vec![coll(0, id, vec![])])).await.xml();
    key_of(first_coll(&r))
}

#[tokio::test]
async fn sync_options_of_real_clients_are_accepted() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    for (version, v16) in [("14.1", false), ("16.1", true)] {
        // Inbox: one Options without Class; Email and SMS; SMS first; Email or SMS alone.
        let shapes: [Vec<Element>; 5] = [
            vec![mobile_opt(None, v16)],
            vec![mobile_opt(Some("Email"), v16)],
            vec![mobile_opt(Some("Email"), v16), sync_opt(Some("SMS"), vec![])],
            vec![sync_opt(Some("SMS"), vec![]), mobile_opt(Some("Email"), v16)],
            vec![mobile_opt(Some("SMS"), v16)],
        ];
        for (i, options) in shapes.into_iter().enumerate() {
            let k = key_zero(&e, version, &ids["Inbox"]).await;
            let (global, coll_status) = sync_with_options(&e, version, &ids["Inbox"], &k, options).await;
            assert_eq!(global, None, "{version} inbox shape {i}");
            assert!(!matches!(coll_status.as_deref(), Some("3" | "4")), "{version} inbox shape {i}");
        }
        // Calendar, Contacts, Tasks, Notes: one Options, with the folder's Class or none.
        for folder in ["Calendar", "Contacts", "Tasks", "Notes"] {
            for options in [vec![sync_opt(None, vec![])], vec![sync_opt(Some(folder), vec![])]] {
                let k = key_zero(&e, version, &ids[folder]).await;
                let (global, coll_status) = sync_with_options(&e, version, &ids[folder], &k, options).await;
                assert_eq!(global, None, "{version} {folder}");
                assert!(!matches!(coll_status.as_deref(), Some("3" | "4")), "{version} {folder}");
            }
        }
        // The same Options on the first sync (key 0) are fine too.
        let (global, coll_status) = sync_with_options(&e, version, &ids["Inbox"], "0", vec![mobile_opt(None, v16), sync_opt(Some("SMS"), vec![])]).await;
        assert_eq!((global, coll_status.as_deref()), (None, Some("1")), "{version} key 0");
    }
    // SMS in the Inbox is legal before 14.1 as well (IsClassLegal: Inbox, Outbox, Sent Items).
    let k = key_zero(&e, "14.0", &ids["Inbox"]).await;
    let (global, _) = sync_with_options(&e, "14.0", &ids["Inbox"], &k, vec![sync_opt(Some("SMS"), vec![])]).await;
    assert_eq!(global, None);
    // Another mail folder refuses SMS before 14.1 (the SmsAndChatsSync folder is outside the IPM subtree, so it is not listed).
    let k = key_zero(&e, "14.0", &ids["Deleted Items"]).await;
    let (global, _) = sync_with_options(&e, "14.0", &ids["Deleted Items"], &k, vec![sync_opt(Some("SMS"), vec![])]).await;
    assert_eq!(global.as_deref(), Some("4"));
}

#[tokio::test]
async fn sync_options_errors_fail_the_request_with_status_4() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    for version in ["12.1", "14.1", "16.1"] {
        let inbox = &ids["Inbox"];
        let bad: Vec<(&str, &str, Vec<Element>)> = vec![
            ("Inbox", "no Class + Email", vec![sync_opt(None, vec![]), sync_opt(Some("Email"), vec![])]),
            ("Inbox", "no Class twice", vec![sync_opt(None, vec![]), sync_opt(None, vec![])]),
            ("Inbox", "Email twice", vec![sync_opt(Some("Email"), vec![]), sync_opt(Some("Email"), vec![])]),
            ("Inbox", "Email SMS Email", vec![sync_opt(Some("Email"), vec![]), sync_opt(Some("SMS"), vec![]), sync_opt(Some("Email"), vec![])]),
            ("Inbox", "Email + Contacts", vec![sync_opt(Some("Email"), vec![]), sync_opt(Some("Contacts"), vec![])]),
            ("Inbox", "Calendar class", vec![sync_opt(Some("Calendar"), vec![])]),
            ("Calendar", "Email class", vec![sync_opt(Some("Email"), vec![])]),
            ("Calendar", "no Class + Calendar", vec![sync_opt(None, vec![]), sync_opt(Some("Calendar"), vec![])]),
            ("Contacts", "Contacts twice", vec![sync_opt(Some("Contacts"), vec![]), sync_opt(Some("Contacts"), vec![])]),
            ("Tasks", "SMS class", vec![sync_opt(Some("SMS"), vec![])]),
        ];
        for (folder, name, options) in bad {
            let id = &ids[folder];
            // With the current key, with key 0 and with a key that does not exist (the Options are checked first).
            for key in [key_zero(&e, version, id).await, "0".to_owned(), "99999".to_owned()] {
                let r = e.cmd_v(version, "Sync", &sync_req(vec![coll(&key, id, options.clone())])).await.xml();
                assert_eq!((r.text_of(a::STATUS), r.has(a::COLLECTIONS)), (Some("4"), false), "{version} {folder} {name} key {key}");
            }
        }
        // A wrong key with legal Options is the collection's InvalidSyncKey, not a protocol error. `Class` is an
        // Options element from 14.0 only (v12.x sync-request.xsd), so 12.1 has no Class and an empty Options is fine.
        let legal = match version {
            "12.1" => sync_opt(None, vec![]),
            _ => sync_opt(Some("Email"), vec![]),
        };
        let (global, coll_status) = sync_with_options(&e, version, inbox, "99999", vec![legal]).await;
        assert_eq!((global, coll_status.as_deref()), (None, Some("3")), "{version} bad key");
        // The failing collection fails the request even when an earlier one was fine.
        let k = key_zero(&e, version, &ids["Contacts"]).await;
        let both = sync_req(vec![coll(&k, &ids["Contacts"], vec![sync_opt(None, vec![])]), coll(0, inbox, vec![sync_opt(Some("Calendar"), vec![])])]);
        let r = e.cmd_v(version, "Sync", &both).await.xml();
        assert_eq!((r.text_of(a::STATUS), r.has(a::COLLECTIONS)), (Some("4"), false), "{version} second collection");
    }
}

/// Exchange validates the Sync XML against the XSD of its protocol version before the command runs
/// (`Validator.ValidateXml`): an element the version's `sync-request.xsd` does not list, a value outside the
/// schema's range, or a repeated single-valued element fails the whole request with `Sync/Status 4`. The lab
/// answers the same way (12.1 and 14.1).
#[tokio::test]
async fn sync_options_are_validated_against_the_version_schema() {
    let e = env().await;
    let inbox = folder_ids(&e).await["Inbox"].clone();
    let opt = |kids: Vec<Element>| vec![Element::new(a::OPTIONS).with_all(kids)];
    let bp = |kids: Vec<Element>| Element::new(ab::BODY_PREFERENCE).with_all(kids);
    let rejected: Vec<(&str, &str, Vec<Element>)> = vec![
        // The 2.5 Truncation options are not in the 12.x/14.x schema (the body is chosen by BodyPreference).
        ("12.1", "Truncation", opt(vec![t(a::TRUNCATION, 4)])),
        ("12.1", "RTFTruncation", opt(vec![t(a::RTF_TRUNCATION, 1)])),
        ("14.1", "Truncation", opt(vec![t(a::TRUNCATION, 4)])),
        // Class, BodyPartPreference, MaxItems and RightsManagementSupport come with 14.0.
        ("12.1", "Class", opt(vec![t(a::CLASS, "Email")])),
        ("12.1", "BodyPartPreference", opt(vec![Element::new(ab::BODY_PART_PREFERENCE).with(t(ab::TYPE, 2))])),
        ("12.1", "MaxItems", opt(vec![t(a::MAX_ITEMS, 1)])),
        // BodyPreference: Type 1-4, properties in schema order, Preview at most 255.
        ("14.1", "BodyPreference type 0", opt(vec![bp(vec![t(ab::TYPE, 0)])])),
        ("14.1", "BodyPreference type 5", opt(vec![bp(vec![t(ab::TYPE, 5)])])),
        ("16.1", "BodyPreference out of order", opt(vec![bp(vec![t(ab::TRUNCATION_SIZE, 10), t(ab::TYPE, 1)])])),
        ("14.1", "BodyPreference preview 300", opt(vec![bp(vec![t(ab::TYPE, 1), t(ab::PREVIEW, 300)])])),
        // Element values outside their schema ranges, and single-valued elements twice.
        ("14.1", "MIMESupport 3", opt(vec![t(a::MIME_SUPPORT, 3)])),
        ("14.1", "MIMETruncation 9", opt(vec![t(a::MIME_TRUNCATION, 9)])),
        ("14.1", "MaxItems 0", opt(vec![t(a::MAX_ITEMS, 0)])),
        ("14.1", "two Class", opt(vec![t(a::CLASS, "Email"), t(a::CLASS, "Email")])),
        ("14.1", "two MIMESupport", opt(vec![t(a::MIME_SUPPORT, 1), t(a::MIME_SUPPORT, 2)])),
    ];
    for (version, name, options) in rejected {
        let (global, coll) = sync_with_options(&e, version, &inbox, "0", options).await;
        assert_eq!((global.as_deref(), coll), (Some("4"), None), "{version} {name}");
    }
    // The schema accepts these; the empty Options is a no-op (lab).
    let valid: Vec<(&str, &str, Vec<Element>)> = vec![
        ("14.1", "empty Options", opt(vec![])),
        ("14.1", "body preference", opt(vec![bp(vec![t(ab::TYPE, 1), t(ab::TRUNCATION_SIZE, 0)])])),
        ("14.1", "max items and class", opt(vec![t(a::MAX_ITEMS, 1), t(a::CLASS, "Email")])),
        ("14.1", "mime support and truncation", opt(vec![t(a::MIME_SUPPORT, 2), t(a::MIME_TRUNCATION, 8)])),
        (
            "16.1",
            "body part preference preview",
            opt(vec![Element::new(ab::BODY_PART_PREFERENCE).with_all(vec![t(ab::TYPE, 2), t(ab::PREVIEW, 30)])]),
        ),
    ];
    for (version, name, options) in valid {
        let k = key_zero(&e, version, &inbox).await;
        let (global, _) = sync_with_options(&e, version, &inbox, &k, options).await;
        assert_eq!(global, None, "{version} {name}");
    }
}

#[tokio::test]
async fn filter_types_are_validated_for_the_class() {
    let e = env().await;
    let inbox = folder_ids(&e).await["Inbox"].clone();
    let filter = |v: &str| vec![Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, v))];
    for v in ["0", "1", "5"] {
        let key = key_zero(&e, "14.1", &inbox).await;
        let (global, _coll) = sync_with_options(&e, "14.1", &inbox, &key, filter(v)).await;
        assert!(global.is_none(), "filter {v} must not be a protocol error: {global:?}");
    }
    for v in ["6", "7", "8", "9", "10", "11", "-1", "x"] {
        let key = key_zero(&e, "14.1", &inbox).await;
        let r = e.cmd_v("14.1", "Sync", &sync_req(vec![coll(&key, &inbox, filter(v))])).await.xml();
        assert_eq!((r.text_of(a::STATUS), r.has(a::COLLECTIONS)), (Some("4"), false), "filter {v}");
    }
}

#[tokio::test]
async fn sync_options_are_not_checked_for_drafts_before_16_0() {
    let e = env().await;
    let drafts = folder_ids(&e).await["Drafts"].clone();
    let (global, coll_status) = sync_with_options(&e, "14.1", &drafts, "0", vec![sync_opt(Some("Calendar"), vec![])]).await;
    assert_eq!((global, coll_status.as_deref()), (None, Some("1")));
    let (global, _) = sync_with_options(&e, "14.1", &drafts, "0", vec![sync_opt(None, vec![]), sync_opt(None, vec![])]).await;
    assert_eq!(global, None);
    // 16.0 syncs Drafts, so the check applies.
    let (global, _) = sync_with_options(&e, "16.0", &drafts, "0", vec![sync_opt(Some("Calendar"), vec![])]).await;
    assert_eq!(global.as_deref(), Some("4"));
}

#[tokio::test]
async fn drafts_are_not_synchronised_before_16_0() {
    let e = env().await;
    let drafts = folder_ids(&e).await["Drafts"].clone();
    let f = e.store.folder_by_role(e.bob, FolderRole::Drafts).await.unwrap();
    e.store.append_message(e.bob, f.id, MSG, Flags::default(), &[], None).await.unwrap();
    let (_, c) = prime(&e, &drafts, vec![]).await;
    assert!(cmd_kinds(&c).is_empty(), "14.1 sees no drafts");
    let r = e.cmd_v("16.0", "Sync", &sync_req(vec![coll(0, &drafts, vec![])])).await.xml();
    let k = key_of(first_coll(&r));
    let r = e.cmd_v("16.0", "Sync", &sync_req(vec![coll(&k, &drafts, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    assert_eq!(cmd_kinds(first_coll(&r)).len(), 1, "16.0 does");
}

#[tokio::test]
async fn ping_parses_strictly() {
    let e = env().await;
    let inbox_id = folder_ids(&e).await["Inbox"].clone();
    let folder = |id: &str, class: Option<&str>| {
        let f = Element::new(pg::FOLDER).with(t(pg::ID, id));
        match class {
            Some(c) => f.with(t(pg::CLASS, c)),
            None => f,
        }
    };
    let ping = |hbi: Option<&str>, folders: Vec<Element>| {
        let mut p = Element::new(pg::PING);
        if let Some(h) = hbi {
            p.push(t(pg::HEARTBEAT_INTERVAL, h));
        }
        if !folders.is_empty() {
            p.push(Element::new(pg::FOLDERS).with_all(folders));
        }
        p
    };
    let status = |r: Element| r.text_of(pg::STATUS).map(str::to_owned);
    // Missing Class, duplicate folder, non-numeric interval, foreign child, empty Ping, another root: status 4.
    assert_eq!(status(e.cmd("Ping", &ping(Some("60"), vec![folder(&inbox_id, None)])).await.xml()).as_deref(), Some("4"));
    assert_eq!(status(e.cmd("Ping", &ping(Some("60"), vec![folder(&inbox_id, Some("Email")), folder(&inbox_id, Some("Email"))])).await.xml()).as_deref(), Some("4"));
    assert_eq!(status(e.cmd("Ping", &ping(Some("abc"), vec![folder(&inbox_id, Some("Email"))])).await.xml()).as_deref(), Some("4"));
    assert_eq!(status(e.cmd("Ping", &Element::new(pg::PING).with(Element::new(pg::FOLDERS).with(Element::new(a::SYNC)))).await.xml()).as_deref(), Some("4"));
    assert_eq!(status(e.cmd("Ping", &Element::new(pg::PING)).await.xml()).as_deref(), Some("4"));
    // Interval below 60 is 5 with the limit; a request without folders and nothing saved is 3.
    let r = e.cmd("Ping", &ping(Some("59"), vec![folder(&inbox_id, Some("Email"))])).await.xml();
    assert_eq!((r.text_of(pg::STATUS), r.text_of(pg::HEARTBEAT_INTERVAL)), (Some("5"), Some("60")));
    assert_eq!(status(e.cmd("Ping", &ping(Some("60"), vec![])).await.xml()).as_deref(), Some("3"));
}

// ---------------------------------------------------------------------- lab-verified additions (round two)

#[tokio::test]
async fn null_sync_is_an_empty_answer_and_replays_only_after_one() {
    let e = env().await;
    let inbox = folder_ids(&e).await["Inbox"].clone();
    let first = e.cmd("Sync", &sync_req(vec![coll(0, &inbox, vec![])])).await.xml();
    let key = key_of(first_coll(&first));
    // Nothing new, no Options, no commands: HTTP 200 with no body at all and no new key.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox, vec![])])).await;
    assert_eq!((r.status, r.body.len()), (StatusCode::OK, 0));
    // An empty request repeats that last (logically empty) request.
    let r = e.send(Env::post_req("bob@example.com", "Sync", "14.1", "DEV1", None)).await;
    assert_eq!((r.status, r.body.len()), (StatusCode::OK, 0));
    // With Options that differ from the cached ones the collection is answered, with a fresh key; the same
    // Options again are a null sync.
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &inbox, vec![body_opts()])])).await.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("1"));
    let key2 = key_of(first_coll(&r));
    assert_ne!(key2, key);
    let r = e.cmd("Sync", &sync_req(vec![coll(&key2, &inbox, vec![body_opts()])])).await;
    assert_eq!(r.body.len(), 0);
}

#[tokio::test]
async fn empty_sync_request_without_a_logically_empty_answer_is_status_13() {
    let e = env().await;
    let inbox = folder_ids(&e).await["Inbox"].clone();
    let _ = e.cmd("Sync", &sync_req(vec![coll(0, &inbox, vec![])])).await;
    // The answer to key 0 moved the key, so it is not logically empty: Exchange clears the flag on every
    // request that is not itself a replay and sets it only after an answer that moved no key.
    let r = e.send(Env::post_req("bob@example.com", "Sync", "14.1", "DEV1", None)).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("13"));
}

#[tokio::test]
async fn sync_needs_a_folder_sync_first_from_12_1() {
    let e = env().await;
    // A device that never synchronised the hierarchy.
    let r = e.send(Env::post_req("bob@example.com", "Sync", "14.1", "FRESH", Some(&sync_req(vec![coll(0, "1", vec![])])))).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.xml().text_of(a::STATUS), Some("12"));
    assert!(r.headers.contains_key("X-MS-RP"), "a new device is told which versions and commands exist");
    // A collection id that is no mailbox folder id: protocol error; a well-formed unknown one: ObjectNotFound.
    let _ = folder_ids(&e).await;
    let r = e.cmd("Sync", &sync_req(vec![coll(0, "RI", vec![])])).await.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("1"));
    // Before 14.0 "RI" is no collection at all.
    let r = e.send(Env::post_req("bob@example.com", "FolderSync", "12.1", "DEV12", Some(&foldersync("0")))).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    let r = e.send(Env::post_req("bob@example.com", "Sync", "12.1", "DEV12", Some(&sync_req(vec![coll(0, "RI", vec![])])))).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("4"));
    assert_eq!(e.cmd("Sync", &sync_req(vec![coll(0, "999999", vec![])])).await.xml().text_of(a::STATUS), Some("8"));
}

#[tokio::test]
async fn gal_search() {
    use ex_wbxml::tags::{gal, search as sr};
    let e = env().await;
    let q = |name: &str, query: &str, range: Option<&str>| {
        let mut opts = Element::new(sr::OPTIONS);
        if let Some(r) = range {
            opts.push(t(sr::RANGE, r));
        }
        Element::new(sr::SEARCH).with(Element::new(sr::STORE).with(t(sr::NAME, name)).with(t(sr::QUERY, query)).with(opts))
    };
    let r = e.cmd("Search", &q("GAL", "alic", Some("0-9"))).await.xml();
    assert_eq!(r.text_of(sr::STATUS), Some("1"));
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!(store.text_of(sr::STATUS), Some("1"));
    let props = store.find(sr::RESULT).unwrap().find(sr::PROPERTIES).unwrap();
    assert_eq!(props.text_of(gal::EMAIL_ADDRESS), Some("alice@example.com"));
    assert_eq!(props.text_of(gal::DISPLAY_NAME), Some("Alice"));
    assert_eq!(store.text_of(sr::RANGE), Some("0-0"));
    assert_eq!(store.text_of(sr::TOTAL), Some("1"));
    // No match: an empty Result and no Range/Total; no Range requested: no Range/Total either.
    let none = e.cmd("Search", &q("GAL", "zzzz", Some("0-9"))).await.xml();
    let store = none.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!((store.text_of(sr::STATUS), store.has(sr::TOTAL)), (Some("1"), false));
    assert!(store.find(sr::RESULT).unwrap().children.is_empty());
    let r = e.cmd("Search", &q("GAL", "alic", None)).await.xml();
    assert!(!r.path(&[sr::RESPONSE, sr::STORE]).unwrap().has(sr::TOTAL));
    // Empty query, bad range and unknown store are request errors.
    for bad in [q("GAL", "", Some("0-9")), q("GAL", "alic", Some("abc")), q("Foo", "alic", Some("0-9"))] {
        let r = e.cmd("Search", &bad).await.xml();
        assert_eq!(r.path(&[sr::RESPONSE, sr::STORE, sr::STATUS]).and_then(|s| s.as_str()), Some("2"));
    }
}

fn mbx_query(classes: &[&str], coll: Option<&str>, extra: Vec<Element>, opts: Vec<Element>) -> Element {
    use ex_wbxml::tags::search as sr;
    let mut and = Element::new(sr::AND);
    for c in classes {
        and.push(t(a::CLASS, c));
    }
    if let Some(c) = coll {
        and.push(t(a::COLLECTION_ID, c));
    }
    for x in extra {
        and.push(x);
    }
    Element::new(sr::SEARCH).with(
        Element::new(sr::STORE).with(t(sr::NAME, "Mailbox")).with(Element::new(sr::QUERY).with(and)).with(Element::new(sr::OPTIONS).with_all(opts)),
    )
}

#[tokio::test]
async fn mailbox_search() {
    use ex_wbxml::tags::{email as em, search as sr};
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::SEEN, &[], None).await.unwrap();
    let status = |r: &Element| r.path(&[sr::RESPONSE, sr::STORE, sr::STATUS]).and_then(|s| s.as_str().map(str::to_owned));

    // No folder sync yet: FolderSyncFirst (status 11).
    let q = mbx_query(&["Email"], None, vec![t(sr::FREE_TEXT, "hello")], vec![Element::new(sr::DEEP_TRAVERSAL)]);
    assert_eq!(status(&e.cmd("Search", &q).await.xml()).as_deref(), Some("11"));

    let inbox_short = folder_ids(&e).await["Inbox"].clone();

    // Free text over the subject, restricted to one collection.
    let q = mbx_query(&["Email"], Some(&inbox_short), vec![t(sr::FREE_TEXT, "hello")], vec![t(sr::RANGE, "0-9")]);
    let r = e.cmd("Search", &q).await.xml();
    assert_eq!(r.text_of(sr::STATUS), Some("1"));
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!(store.text_of(sr::STATUS), Some("1"));
    let res = store.find(sr::RESULT).unwrap();
    assert_eq!(res.text_of(a::CLASS), Some("Email"));
    assert_eq!(res.text_of(a::COLLECTION_ID), Some(inbox_short.as_str()));
    assert!(res.text_of(sr::LONG_ID).is_some());
    assert_eq!(res.find(sr::PROPERTIES).unwrap().text_of(em::SUBJECT), Some("Hello there"));
    assert_eq!(store.text_of(sr::RANGE), Some("0-0"));
    assert_eq!(store.text_of(sr::TOTAL), Some("1"));

    // The body is searched too; the DeepTraversal flag makes a missing collection mean the whole mailbox.
    let q = mbx_query(&["Email"], None, vec![t(sr::FREE_TEXT, "attached")], vec![Element::new(sr::DEEP_TRAVERSAL), t(sr::RANGE, "0-9")]);
    let r = e.cmd("Search", &q).await.xml();
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!(store.find(sr::RESULT).unwrap().find(sr::PROPERTIES).unwrap().text_of(em::SUBJECT), Some("With attachment"));
    // Without it only the (empty) root is searched.
    let q = mbx_query(&["Email"], None, vec![t(sr::FREE_TEXT, "attached")], vec![]);
    let store = e.cmd("Search", &q).await.xml();
    assert!(store.path(&[sr::RESPONSE, sr::STORE, sr::RESULT]).unwrap().children.is_empty());

    // Date and sender restrictions.
    let gt = |v: &str| Element::new(sr::GREATER_THAN).with(Element::new(em::DATE_RECEIVED)).with(t(sr::VALUE, v));
    let q = mbx_query(&[], Some(&inbox_short), vec![gt("2000-01-01T00:00:00.000Z")], vec![t(sr::RANGE, "0-9")]);
    let r = e.cmd("Search", &q).await.xml();
    assert_eq!(r.path(&[sr::RESPONSE, sr::STORE, sr::TOTAL]).and_then(|x| x.as_str()), Some("2"));
    let gt_future = Element::new(sr::GREATER_THAN).with(Element::new(em::DATE_RECEIVED)).with(t(sr::VALUE, "2999-01-01T00:00:00.000Z"));
    let q = mbx_query(&[], Some(&inbox_short), vec![gt_future], vec![t(sr::RANGE, "0-9")]);
    assert!(!e.cmd("Search", &q).await.xml().path(&[sr::RESPONSE, sr::STORE]).unwrap().has(sr::TOTAL));
    let from = Element::new(sr::CONTAINS).with(Element::new(em::FROM)).with(t(sr::VALUE, "nobody@"));
    let q = mbx_query(&[], Some(&inbox_short), vec![from], vec![]);
    assert!(e.cmd("Search", &q).await.xml().path(&[sr::RESPONSE, sr::STORE, sr::RESULT]).unwrap().children.is_empty());

    // Request errors: a Query that is not one And (8), an unknown class (2), nothing but classes (2), an
    // unknown collection (11), a bad Range (2), a bad date (2).
    let bad_q = Element::new(sr::SEARCH).with(Element::new(sr::STORE).with(t(sr::NAME, "Mailbox")).with(Element::new(sr::QUERY).with(t(sr::FREE_TEXT, "x"))));
    assert_eq!(status(&e.cmd("Search", &bad_q).await.xml()).as_deref(), Some("8"));
    let cases = [
        (mbx_query(&["Bogus"], None, vec![t(sr::FREE_TEXT, "x")], vec![]), "2"),
        (mbx_query(&["Email"], None, vec![], vec![]), "2"),
        (mbx_query(&["Email"], Some("987654"), vec![t(sr::FREE_TEXT, "x")], vec![]), "11"),
        (mbx_query(&["Email"], Some(&inbox_short), vec![t(sr::FREE_TEXT, "x")], vec![t(sr::RANGE, "5-1")]), "2"),
        (mbx_query(&["Email"], Some(&inbox_short), vec![gt("not a date")], vec![]), "2"),
        (mbx_query(&["Email"], Some(&inbox_short), vec![Element::new(sr::EQUAL_TO)], vec![]), "2"),
    ];
    for (q, want) in cases {
        assert_eq!(status(&e.cmd("Search", &q).await.xml()).as_deref(), Some(want));
    }
    // A range beyond MaxMailboxSearchResults is status 12.
    let q = mbx_query(&["Email"], Some(&inbox_short), vec![t(sr::FREE_TEXT, "hello")], vec![t(sr::RANGE, "100-109")]);
    assert_eq!(status(&e.cmd("Search", &q).await.xml()).as_deref(), Some("12"));
}

/// `FreeText` is an AQS query: a `name:` qualifier searches only that property (`SearchFilterGenerator.Execute` ->
/// `AqsParser.ParseAndBuildQuery` -> `QueryFilterBuilder`), a quoted string is a phrase, and an unbuildable query
/// searches the whole string as one phrase (`ParseOption.SuppressError` -> `BuildAllFilter`).
#[tokio::test]
async fn mailbox_search_free_text_fields() {
    use ex_wbxml::tags::search as sr;
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let carol = b"From: Carol <carol@example.com>\r\nTo: bob@example.com\r\nCc: dave@example.com\r\nSubject: Weekly report\r\nMessage-ID: <c@example.com>\r\n\r\nNumbers and figures about the budget\r\n";
    e.store.append_message(e.bob, inbox.id, carol, Flags::default(), &[], None).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let short = folder_ids(&e).await["Inbox"].clone();
    macro_rules! search {
        ($q:expr) => {
            mbx_search_subjects(&e, $q, Some(&short), vec![t(sr::RANGE, "0-9")]).await
        };
    }
    let found = |subjects: &[String], s: &str| subjects.iter().any(|x| x == s);
    // A bare word searches every indexed property (subject, sender, recipients, body).
    for q in ["carol", "weekly", "budget", "dave"] {
        let (status, subjects) = search!(q);
        assert_eq!(status, "1", "{q}");
        assert!(found(&subjects, "Weekly report"), "{q}: {subjects:?}");
    }
    // A qualifier restricts the term to its property; the word is elsewhere only in the other field.
    for q in ["from:carol", "subject:weekly", "body:budget", "to:bob", "cc:dave"] {
        let (_, subjects) = search!(q);
        assert!(found(&subjects, "Weekly report"), "{q}: {subjects:?}");
    }
    for q in ["from:budget", "body:carol", "subject:budget", "cc:carol", "to:carol"] {
        let (status, subjects) = search!(q);
        assert_eq!(status, "1", "{q}");
        assert!(!found(&subjects, "Weekly report"), "{q}: {subjects:?}");
    }
    // Quoted: a phrase of that property; punctuation inside a phrase is word-broken like the stored text.
    assert!(found(&search!("subject:\"weekly report\"").1, "Weekly report"));
    assert!(found(&search!("from:\"carol@example.com\"").1, "Weekly report"));
    assert!(!found(&search!("subject:\"weekly budget\"").1, "Weekly report"));
    // kind: selects the item class; Email covers IPM.Note.
    assert!(found(&search!("kind:email").1, "Weekly report"));
    assert!(!found(&search!("kind:contact").1, "Weekly report"));
    // Unknown property and invalid kind: SuppressError searches the whole query as one phrase (no result here).
    for q in ["bogus:carol", "kind:bogus"] {
        let (status, subjects) = search!(q);
        assert_eq!(status, "1", "{q}");
        assert!(subjects.is_empty(), "{q}: {subjects:?}");
    }
}

/// A `Mailbox` search of one free text query; returns the store status and the subjects of the results.
async fn mbx_search_subjects(e: &Env, free: &str, coll: Option<&str>, opts: Vec<Element>) -> (String, Vec<String>) {
    use ex_wbxml::tags::{email as em, search as sr};
    let req = mbx_query(&["Email"], coll, vec![t(sr::FREE_TEXT, free)], opts);
    let r = e.cmd("Search", &req).await.xml();
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    let subjects =
        store.find_all(sr::RESULT).filter_map(|x| x.find(sr::PROPERTIES).and_then(|p| p.text_of(em::SUBJECT)).map(str::to_owned)).collect();
    (store.text_of(sr::STATUS).unwrap_or("").to_owned(), subjects)
}

/// Folder scope (`AirSync:CollectionId` + `DeepTraversal`) and the MaxMailboxSearchResults cap of the search folder
/// (`MailboxSearchProvider.ParseQueryNode` and `BuildResponse`; GlobalSettingsSchema: 100).
#[tokio::test]
async fn mailbox_search_scope_and_cap() {
    use ex_wbxml::tags::search as sr;
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let sent = e.store.folder_by_role(e.bob, FolderRole::SentItems).await.unwrap();
    let ids = folder_ids(&e).await;
    let (inbox_short, sent_short) = (ids["Inbox"].clone(), ids["Sent Items"].clone());
    let msg = |i: usize, subject: &str, body: &str| format!("From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: {subject}\r\nMessage-ID: <s{i}@example.com>\r\n\r\n{body}\r\n");
    e.store.append_message(e.bob, inbox.id, msg(1, "Inbox scope", "scopeword here").as_bytes(), Flags::default(), &[], None).await.unwrap();
    e.store.append_message(e.bob, sent.id, msg(2, "Sent scope", "scopeword here").as_bytes(), Flags::default(), &[], None).await.unwrap();
    let subjects = |r: &Element| -> Vec<String> {
        r.path(&[sr::RESPONSE, sr::STORE])
            .unwrap()
            .find_all(sr::RESULT)
            .filter_map(|x| x.find(sr::PROPERTIES).and_then(|p| p.text_of(ex_wbxml::tags::email::SUBJECT)).map(str::to_owned))
            .collect()
    };
    let range_0_9 = || vec![t(sr::RANGE, "0-9")];
    let deep_0_9 = || vec![t(sr::RANGE, "0-9"), Element::new(sr::DEEP_TRAVERSAL)];
    // The named collection only; a missing collection searches the root, and DeepTraversal makes it the mailbox.
    assert_eq!(subjects(&mbx_search(&e, Some(&inbox_short), "scopeword", range_0_9()).await), ["Inbox scope"]);
    assert_eq!(subjects(&mbx_search(&e, Some(&sent_short), "scopeword", range_0_9()).await), ["Sent scope"]);
    let mut both = subjects(&mbx_search(&e, None, "scopeword", deep_0_9()).await);
    both.sort();
    assert_eq!(both, ["Inbox scope", "Sent scope"]);
    assert!(subjects(&mbx_search(&e, None, "scopeword", range_0_9()).await).is_empty());

    // The cap: 120 matches, the search folder keeps MaxMailboxSearchResults (100), newest first.
    for i in 0..120usize {
        let raw = msg(100 + i, &format!("Cap {i}"), "capword");
        e.store.append_message(e.bob, inbox.id, raw.as_bytes(), Flags::default(), &[], None).await.unwrap();
    }
    let r = mbx_search(&e, Some(&inbox_short), "capword", vec![t(sr::RANGE, "0-199")]).await;
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!(store.find_all(sr::RESULT).count(), 100, "the cap is MaxMailboxSearchResults");
    assert_eq!(store.text_of(sr::STATUS), Some("12"), "min + returned == MaxMailboxSearchResults");
    assert_eq!(store.text_of(sr::RANGE), Some("0-99"));
    assert_eq!(store.text_of(sr::TOTAL), Some("100"));
    let r = mbx_search(&e, Some(&inbox_short), "capword", vec![t(sr::RANGE, "0-9")]).await;
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!((store.find_all(sr::RESULT).count(), store.text_of(sr::STATUS), store.text_of(sr::RANGE), store.text_of(sr::TOTAL)), (10, Some("1"), Some("0-9"), Some("100")));
    let r = mbx_search(&e, Some(&inbox_short), "capword", vec![t(sr::RANGE, "50-59")]).await;
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!((store.text_of(sr::STATUS), store.text_of(sr::RANGE), store.text_of(sr::TOTAL)), (Some("1"), Some("50-59"), Some("100")));
    let r = mbx_search(&e, Some(&inbox_short), "capword", vec![t(sr::RANGE, "95-99")]).await;
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!((store.find_all(sr::RESULT).count(), store.text_of(sr::STATUS)), (5, Some("12")));
    let r = mbx_search(&e, Some(&inbox_short), "capword", vec![t(sr::RANGE, "100-109")]).await;
    let store = r.path(&[sr::RESPONSE, sr::STORE]).unwrap();
    assert_eq!(store.text_of(sr::STATUS), Some("12"));
    assert!(store.find(sr::RESULT).is_some_and(|x| x.children.is_empty()));
    assert!(!store.has(sr::TOTAL));

    // Digits past the 32-bit bound int.Parse reads are an OverflowException nothing catches
    // (HTTP 500, not a panic); text that is no `digits-digits` is a protocol error.
    let req = mbx_query(&["Email"], Some(&inbox_short), vec![t(sr::FREE_TEXT, "capword")], vec![t(sr::RANGE, "0-18446744073709551615")]);
    assert_eq!(e.cmd("Search", &req).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    let r = mbx_search(&e, Some(&inbox_short), "capword", vec![t(sr::RANGE, "abc")]).await;
    assert_eq!(r.path(&[sr::RESPONSE, sr::STORE, sr::STATUS]).and_then(|s| s.as_str()), Some("2"));
}

/// A `Mailbox` search of one free text query over Email items.
async fn mbx_search(e: &Env, coll: Option<&str>, free: &str, opts: Vec<Element>) -> Element {
    use ex_wbxml::tags::search as sr;
    let req = mbx_query(&["Email"], coll, vec![t(sr::FREE_TEXT, free)], opts);
    e.cmd("Search", &req).await.xml()
}

/// Search and Find answer the same bytes with the full-text index as without it (messages found by subject, body, a
/// second text part, an attachment name; before and after messages changed).
#[tokio::test]
async fn search_and_find_answer_the_same_with_the_index() {
    use ex_wbxml::tags::{find as fi, search as sr};
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let sent = e.store.folder_by_role(e.bob, FolderRole::SentItems).await.unwrap();
    let words = ["budget", "Budget2026", "meeting", "Müller", "invoice", "zebra", "zebrafish", "quarterly", "report"];
    let mut ids = Vec::new();
    for i in 0..60usize {
        let body = format!("{} {} {}", words[i % 9], words[(i * 7 + 1) % 9], words[(i * 5 + 2) % 9]);
        let raw = match i % 3 {
            0 => format!("From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: {} {i}\r\nMessage-ID: <s{i}@example.com>\r\n\r\n{body}\r\n", words[i % 7]),
            1 => format!("From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: plain {i}\r\nMessage-ID: <s{i}@example.com>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nfirst {body}\r\n--b\r\nContent-Type: text/plain\r\n\r\nsecond {}\r\n--b--\r\n", words[(i + 3) % 9]),
            _ => format!("From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: attached {i}\r\nMessage-ID: <s{i}@example.com>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\n{body}\r\n--b\r\nContent-Type: application/pdf; name=\"{}.pdf\"\r\nContent-Disposition: attachment; filename=\"{}.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8=\r\n--b--\r\n", words[i % 9], words[i % 9]),
        };
        let folder = if i % 4 == 0 { sent.id } else { inbox.id };
        ids.push(e.store.append_message(e.bob, folder, raw.as_bytes(), Flags::default(), &[], None).await.unwrap().id);
    }
    // The same text in another mailbox must not turn up for bob.
    let a_inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.alice, a_inbox.id, b"Subject: zzalice only\r\n\r\nzebra budget\r\n", Flags::default(), &[], None).await.unwrap();
    let short = folder_ids(&e).await["Inbox"].clone();
    let queries = ["budget", "bud", "\"zebra\"", "zebra budget", "second zebrafish", "quarterly.pdf", "Müller", "\"eeting rep\"", "NEAR(a b)", "'; DROP TABLE item; --", "kind:report", "zzalice"];
    let search = |q: &str| mbx_query(&["Email"], None, vec![t(sr::FREE_TEXT, q)], vec![Element::new(sr::DEEP_TRAVERSAL), t(sr::RANGE, "0-99")]);
    let guid = "6f2f6c3e-8c1d-4f5a-9b1c-2f4f3a5b6c7d";
    let find = |q: &str| {
        let c = Element::new(fi::QUERY).with(t(a::CLASS, "Email")).with(t(a::COLLECTION_ID, &short)).with(t(fi::FREE_TEXT, q));
        Element::new(fi::FIND).with(t(fi::SEARCH_ID, guid)).with(Element::new(fi::EXECUTE_SEARCH).with(Element::new(fi::MAIL_BOX_SEARCH_CRITERION).with(c).with(Element::new(fi::OPTIONS).with(t(fi::RANGE, "0-99")))))
    };
    // Folder ids must be known to the device first.
    let mut before = Vec::new();
    for q in queries {
        before.push((e.cmd("Search", &search(q)).await.body, e.cmd_v("16.1", "Find", &find(q)).await.body));
    }
    assert!(before.iter().any(|(s, _)| s.len() > 200), "the probes find something");
    ex_eas::enable_search_index(&e.store).await.unwrap();
    let drain = || async {
        let mut after = 0;
        while let (_, Some(last)) = e.store.index_pending(after, 100).await.unwrap() {
            after = last;
        }
    };
    // Partly indexed, then complete: the same answers.
    e.store.index_pending(0, 20).await.unwrap();
    for (q, was) in queries.iter().zip(&before) {
        assert_eq!(e.cmd("Search", &search(q)).await.body, was.0, "partial, Search {q:?}");
        assert_eq!(e.cmd_v("16.1", "Find", &find(q)).await.body, was.1, "partial, Find {q:?}");
    }
    drain().await;
    for (q, was) in queries.iter().zip(&before) {
        assert_eq!(e.cmd("Search", &search(q)).await.body, was.0, "complete, Search {q:?}");
        assert_eq!(e.cmd_v("16.1", "Find", &find(q)).await.body, was.1, "complete, Find {q:?}");
    }
    // After changes the index follows the messages: the replaced message is found by its new text (the scan check is the
    // property test in `ex-eas/src/tests_search_index.rs`).
    e.store.replace_message_content(e.bob, ids[1], b"From: x@example.com\r\nSubject: changed\r\n\r\nuniqueword9\r\n").await.unwrap();
    e.store.delete_item(e.bob, ids[2]).await.unwrap();
    e.store.move_item(e.bob, ids[3], inbox.id).await.unwrap();
    let changed = e.cmd("Search", &search("uniqueword9")).await.body;
    assert!(changed.len() > 200, "the replaced message is found by its new text");
}

#[tokio::test]
async fn find_and_validate_cert() {
    use ex_wbxml::tags::{email as em, find as fi, validatecert as vc};
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let short = folder_ids(&e).await["Inbox"].clone();
    let req = |search_id: &str, class: &str, coll: &str, text: &str| {
        let mut q = Element::new(fi::QUERY).with(t(a::CLASS, class));
        if !coll.is_empty() {
            q.push(t(a::COLLECTION_ID, coll));
        }
        q.push(t(fi::FREE_TEXT, text));
        Element::new(fi::FIND)
            .with(t(fi::SEARCH_ID, search_id))
            .with(Element::new(fi::EXECUTE_SEARCH).with(Element::new(fi::MAIL_BOX_SEARCH_CRITERION).with(q).with(Element::new(fi::OPTIONS).with(t(fi::RANGE, "0-9")))))
    };
    let guid = "6f2f6c3e-8c1d-4f5a-9b1c-2f4f3a5b6c7d";
    let r = e.cmd_v("16.1", "Find", &req(guid, "Email", &short, "hello")).await.xml();
    assert_eq!(r.text_of(fi::STATUS), Some("1"));
    let resp = r.find(fi::RESPONSE).unwrap();
    assert_eq!(resp.text_of(ex_wbxml::tags::itemoperations::STORE), Some("Mailbox"));
    let res = resp.find(fi::RESULT).unwrap();
    assert_eq!(res.text_of(a::CLASS), Some("Email"));
    assert_eq!(res.find(fi::PROPERTIES).unwrap().text_of(em::SUBJECT), Some("Hello there"));
    assert_eq!(resp.text_of(fi::TOTAL), Some("1"));
    // Before 16.1 Find is answered with Status 2 (live).
    assert_eq!(e.cmd_v("14.1", "Find", &req(guid, "Email", &short, "hello")).await.xml().text_of(fi::STATUS), Some("2"));
    // A search id that is no GUID, a class other than Email and an unknown collection are request errors.
    assert_eq!(e.cmd_v("16.1", "Find", &req("nope", "Email", &short, "hello")).await.xml().text_of(fi::STATUS), Some("2"));
    assert_eq!(e.cmd_v("16.1", "Find", &req(guid, "Calendar", &short, "hello")).await.xml().text_of(fi::STATUS), Some("2"));
    assert_eq!(e.cmd_v("16.1", "Find", &req(guid, "Email", "424242", "hello")).await.xml().text_of(fi::STATUS), Some("3"));
    assert_eq!(e.cmd_v("16.1", "Find", &req(guid, "Email", &short, "")).await.xml().text_of(fi::STATUS), Some("2"));
    // GAL
    let gal_req = Element::new(fi::FIND).with(t(fi::SEARCH_ID, guid)).with(
        Element::new(fi::EXECUTE_SEARCH).with(Element::new(fi::GAL_SEARCH_CRITERION).with(t(fi::QUERY, "alice")).with(Element::new(fi::OPTIONS).with(t(fi::RANGE, "0-9")))),
    );
    let r = e.cmd_v("16.1", "Find", &gal_req).await.xml();
    let resp = r.find(fi::RESPONSE).unwrap();
    assert_eq!(
        resp.find(fi::RESULT).unwrap().find(fi::PROPERTIES).unwrap().text_of(ex_wbxml::tags::gal::EMAIL_ADDRESS),
        Some("alice@example.com")
    );
    assert_eq!(resp.text_of(fi::TOTAL), Some("1"));

    // ValidateCert: a self-signed certificate is from an untrusted source (4); garbage is 3.
    let cert = rcgen::generate_simple_self_signed(vec!["bob.example.com".to_string()]).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(cert.cert.der());
    let vreq = |certs: &[&str], crl: bool| {
        let mut c = Element::new(vc::CERTIFICATES);
        for x in certs {
            c.push(t(vc::CERTIFICATE, x));
        }
        let mut r = Element::new(vc::VALIDATE_CERT).with(c);
        if crl {
            r.push(t(vc::CHECK_CRL, 1));
        }
        r
    };
    let r = e.cmd_v("14.1", "ValidateCert", &vreq(&[&b64], false)).await.xml();
    assert_eq!(r.text_of(vc::STATUS), Some("1"));
    let st: Vec<_> = r.find_all(vc::CERTIFICATE).map(|c| c.text_of(vc::STATUS).unwrap_or("")).collect();
    assert_eq!(st, ["4"]);
    // A certificate that cannot be read fails the whole request (live), as does an unknown child element.
    let r = e.cmd_v("14.1", "ValidateCert", &vreq(&["AAAA"], false)).await.xml();
    assert_eq!((r.text_of(vc::STATUS), r.has(vc::CERTIFICATE)), (Some("2"), false));
    let bad = Element::new(vc::VALIDATE_CERT).with(t(vc::STATUS, 1));
    assert_eq!(e.cmd_v("14.1", "ValidateCert", &bad).await.xml().text_of(vc::STATUS), Some("2"));
}

#[tokio::test]
async fn legacy_commands_are_a_bad_request_and_unknown_ones_not_implemented() {
    let e = env().await;
    for cmd in ["GetHierarchy", "CreateCollection", "DeleteCollection", "MoveCollection"] {
        let r = e.cmd(cmd, &foldersync("0")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{cmd}");
        assert!(r.headers.contains_key("MS-Server-ActiveSync"));
    }
    assert_eq!(e.cmd("Notify", &foldersync("0")).await.status, StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn a_partnership_beyond_the_device_limit_is_refused_with_177() {
    let e = env().await;
    for i in 0..100 {
        let r = e.send(Env::post_req("bob@example.com", "FolderSync", "14.1", &format!("LIM{i}"), Some(&foldersync("0")))).await;
        assert_eq!(r.xml().text_of(fh::STATUS), Some("1"), "device {i}");
    }
    // The 101st: status 177 in the body at 14.1, a bare 403 before.
    let r = e.send(Env::post_req("bob@example.com", "FolderSync", "14.1", "LIMX", Some(&foldersync("0")))).await;
    assert_eq!((r.status, r.xml().text_of(fh::STATUS)), (StatusCode::OK, Some("177")));
    let r = e.send(Env::post_req("bob@example.com", "FolderSync", "14.0", "LIMY", Some(&foldersync("0")))).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Known devices keep working.
    let r = e.send(Env::post_req("bob@example.com", "FolderSync", "14.1", "LIM5", Some(&foldersync("0")))).await;
    assert_eq!(r.xml().text_of(fh::STATUS), Some("1"));
}

#[tokio::test]
async fn sendmail_before_14_0_rejects_a_wbxml_body() {
    // Before 14.0 the body must be message/rfc822 (lab 12.1: a WBXML
    // SendMail answers HTTP 400, no WBXML document).
    let e = env().await;
    let body = Element::new(ex_wbxml::tags::composemail::SEND_MAIL)
        .with(t(ex_wbxml::tags::composemail::CLIENT_ID, "c1"))
        .with(t(ex_wbxml::tags::composemail::MIME, "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: x\r\n\r\ny\r\n"));
    let r = e.send(Env::post_req("bob@example.com", "SendMail", "12.1", "DEV1", Some(&body))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.is_empty() || !r.headers.get(header::CONTENT_TYPE).is_some_and(|v| v == "application/vnd.ms-sync.wbxml"));
}

#[tokio::test]
async fn sendmail_needs_wbxml_from_14_0_and_status_codes_for_bad_documents() {
    let e = env().await;
    // message/rfc822 bodies belong to 12.x only.
    let mut req = Env::post_req("bob@example.com", "SendMail&SaveInSent=T", "14.1", "DEV1", None);
    *req.body_mut() = Body::from("From: bob@example.com\r\nTo: alice@example.com\r\nSubject: x\r\n\r\nhi\r\n");
    req.headers_mut().insert(header::CONTENT_TYPE, "message/rfc822".parse().unwrap());
    assert_eq!(e.send(req).await.xml().text_of(ex_wbxml::tags::composemail::STATUS), Some("101"));
    // No body at all: 101. A Mime element without content: 102. Not a message: no recipients (119).
    let r = e.send(Env::post_req("bob@example.com", "SendMail", "14.1", "DEV1", None)).await.xml();
    assert_eq!(r.text_of(ex_wbxml::tags::composemail::STATUS), Some("101"));
}

#[tokio::test]
async fn moveitems_judges_the_source_first() {
    use ex_wbxml::tags::move_ as mv;
    let e = env().await;
    let ids = folder_ids(&e).await;
    let m = |src: &str, from: &str, to: &str| {
        Element::new(mv::MOVE_ITEMS).with(Element::new(mv::MOVE).with(t(mv::SRC_MSG_ID, src)).with(t(mv::SRC_FLD_ID, from)).with(t(mv::DST_FLD_ID, to)))
    };
    let status = |r: Element| r.find(mv::RESPONSE).and_then(|x| x.text_of(mv::STATUS)).map(str::to_owned);
    let (inbox, sent) = (&ids["Inbox"], &ids["Sent Items"]);
    // An unknown source item beats an unknown destination and "same folder".
    assert_eq!(status(e.cmd("MoveItems", &m(&format!("{inbox}:999"), inbox, "999999")).await.xml()).as_deref(), Some("1"));
    assert_eq!(status(e.cmd("MoveItems", &m(&format!("{inbox}:999"), inbox, inbox)).await.xml()).as_deref(), Some("1"));
    // A move with no Move element is the validation reply.
    let r = e.cmd("MoveItems", &Element::new(mv::MOVE_ITEMS)).await.xml();
    assert_eq!(status(r).as_deref(), Some("5"));
    let _ = sent;
}


// ---------------------------------------------------------------------- meetings

const EWS_NS: &str = r#"xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types""#;

impl Env {
    /// An EWS call as `user` (the organizer creates meetings through it).
    async fn ews_as(&self, user: &str, body: &str) -> String {
        let xml = format!(r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope {EWS_NS}><s:Header><t:RequestServerVersion Version="Exchange2013_SP1"/></s:Header><s:Body>{body}</s:Body></s:Envelope>"#);
        let req = Request::builder()
            .method("POST")
            .uri("/EWS/Exchange.asmx")
            .header(header::AUTHORIZATION, basic(user))
            .header(header::CONTENT_TYPE, "text/xml; charset=utf-8")
            .body(Body::from(xml))
            .unwrap();
        let r = self.ews.clone().oneshot(req).await.unwrap();
        assert_eq!(r.status(), 200);
        String::from_utf8(axum::body::to_bytes(r.into_body(), 1 << 26).await.unwrap().to_vec()).unwrap()
    }

    /// Alice invites Bob to a meeting tomorrow at 10:00 UTC (`series`: a weekly series of 4).
    async fn invite(&self, subject: &str, series: bool) {
        let day = (chrono::Utc::now() + chrono::Duration::days(2)).date_naive();
        let recurrence = if series {
            let wd = day.format("%A");
            format!(r#"<t:Recurrence><t:WeeklyRecurrence><t:Interval>1</t:Interval><t:DaysOfWeek>{wd}</t:DaysOfWeek></t:WeeklyRecurrence><t:NumberedRecurrence><t:StartDate>{day}</t:StartDate><t:NumberOfOccurrences>4</t:NumberOfOccurrences></t:NumberedRecurrence></t:Recurrence>"#)
        } else {
            String::new()
        };
        let x = self
            .ews_as(
                "alice@example.com",
                &format!(
                    r#"<m:CreateItem SendMeetingInvitations="SendOnlyToAll"><m:Items><t:CalendarItem><t:Subject>{subject}</t:Subject><t:Body BodyType="Text">agenda</t:Body><t:Start>{day}T10:00:00Z</t:Start><t:End>{day}T11:00:00Z</t:End><t:Location>Room 1</t:Location>{recurrence}<t:RequiredAttendees><t:Attendee><t:Mailbox><t:EmailAddress>bob@example.com</t:EmailAddress></t:Mailbox></t:Attendee></t:RequiredAttendees></t:CalendarItem></m:Items></m:CreateItem>"#
                ),
            )
            .await;
        assert!(x.contains(r#"ResponseClass="Success""#), "{x}");
    }

    async fn bob_cmd(&self, version: &str, cmd: &str, body: &Element) -> Resp {
        self.cmd_v(version, cmd, body).await
    }
}

/// Bob's first synced item of a folder (with the collection id and the item's ServerId).
async fn first_add(e: &Env, version: &str, folder: &str) -> (String, String, Element) {
    let r = e.bob_cmd(version, "FolderSync", &foldersync("0")).await.xml();
    let cid = folder_map(&r)[folder].clone();
    let r = e.bob_cmd(version, "Sync", &sync_req(vec![coll(0, &cid, vec![])])).await.xml();
    let k = key_of(first_coll(&r));
    let r = e.bob_cmd(version, "Sync", &sync_req(vec![coll(&k, &cid, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    let add = first_coll(&r).find(a::COMMANDS).unwrap().find(a::ADD).unwrap_or_else(|| panic!("no item in {folder}")).clone();
    (cid, add.text_of(a::SERVER_ID).unwrap().to_owned(), add.find(a::APPLICATION_DATA).unwrap().clone())
}

fn meeting_resp(requests: Vec<Element>) -> Element {
    use ex_wbxml::tags::meetingresponse as mr;
    Element::new(mr::MEETING_RESPONSE).with_all(requests)
}

fn meeting_req(cid: &str, rid: &str, answer: i32, extra: Vec<Element>) -> Element {
    use ex_wbxml::tags::meetingresponse as mr;
    Element::new(mr::REQUEST).with(t(mr::USER_RESPONSE, answer)).with(t(mr::COLLECTION_ID, cid)).with(t(mr::REQUEST_ID, rid)).with_all(extra)
}

async fn folder_subjects(e: &Env, account: i64, role: FolderRole) -> Vec<(String, String)> {
    let f = e.store.folder_by_role(account, role).await.unwrap();
    e.store.items(account, f.id).await.unwrap().into_iter().map(|i| (i.item_class, i.subject)).collect()
}

#[tokio::test]
async fn meeting_request_is_synced_with_its_meetingrequest_element() {
    use ex_wbxml::tags::{email2 as em2, meetingresponse as mr};
    let e = env().await;
    e.invite("Planning", false).await;
    let (_, _, ad) = first_add(&e, "14.1", "Inbox").await;
    assert_eq!(ad.text_of(em::MESSAGE_CLASS), Some("IPM.Schedule.Meeting.Request"));
    assert_eq!(ad.text_of(em::CONTENT_CLASS), Some("urn:content-classes:calendarmessage"));
    let m = ad.find(em::MEETING_REQUEST).expect("MeetingRequest");
    let day = (chrono::Utc::now() + chrono::Duration::days(2)).date_naive();
    assert_eq!(m.text_of(em::START_TIME), Some(format!("{day}T10:00:00.000Z").as_str()));
    assert_eq!(m.text_of(em::END_TIME), Some(format!("{day}T11:00:00.000Z").as_str()));
    assert_eq!(m.text_of(em::ALL_DAY_EVENT), Some("0"));
    assert_eq!(m.text_of(em::INSTANCE_TYPE), Some("0"));
    assert_eq!(m.text_of(em::LOCATION), Some("Room 1"));
    assert!(m.text_of(em::ORGANIZER).unwrap().contains("alice@example.com"));
    assert_eq!(m.text_of(em::RESPONSE_REQUESTED), Some("1"));
    assert_eq!(m.text_of(em::SENSITIVITY), Some("0"));
    assert!(m.text_of(em::TIME_ZONE).is_some());
    assert!(m.text_of(em::GLOBAL_OBJ_ID).is_some());
    assert!(m.text_of(em::DT_STAMP).is_some());
    // 14.1 adds MeetingMessageType (new request); no UID before 16.0.
    assert_eq!(m.text_of(em2::MEETING_MESSAGE_TYPE), Some("1"));
    assert!(!m.has(cal::UID));
    // Elements follow MeetingRequestData's key order.
    let order: Vec<_> = m.children.iter().map(|c| c.tag).collect();
    let pos = |tag| order.iter().position(|x| *x == tag).unwrap();
    assert!(pos(em::START_TIME) < pos(em::END_TIME) && pos(em::LOCATION) < pos(em::ORGANIZER) && pos(em::SENSITIVITY) < pos(em::TIME_ZONE) && pos(em::TIME_ZONE) < pos(em::GLOBAL_OBJ_ID));
    let _ = mr::STATUS;

    // 12.1 has no MeetingMessageType; 16.1 has UID and an enhanced Location, and no GlobalObjId.
    let (_, _, ad) = first_add(&e, "12.1", "Inbox").await;
    let m = ad.find(em::MEETING_REQUEST).unwrap();
    assert!(!m.has(em2::MEETING_MESSAGE_TYPE) && m.has(em::GLOBAL_OBJ_ID));
    let (_, _, ad) = first_add(&e, "16.1", "Inbox").await;
    let m = ad.find(em::MEETING_REQUEST).unwrap();
    assert!(m.text_of(cal::UID).is_some_and(|u| !u.is_empty()));
    assert!(!m.has(em::GLOBAL_OBJ_ID));
    assert_eq!(m.find(ab::LOCATION).unwrap().text_of(ab::DISPLAY_NAME), Some("Room 1"));
    assert!(!m.has(em::LOCATION));
}

#[tokio::test]
async fn meeting_request_of_a_series_carries_the_recurrence() {
    let e = env().await;
    e.invite("Weekly", true).await;
    let (_, _, ad) = first_add(&e, "14.1", "Inbox").await;
    let m = ad.find(em::MEETING_REQUEST).unwrap();
    assert_eq!(m.text_of(em::INSTANCE_TYPE), Some("1"));
    let rec = m.find(em::RECURRENCES).unwrap().find(em::RECURRENCE).unwrap();
    assert_eq!(rec.text_of(em::TYPE), Some("1"));
    assert_eq!(rec.text_of(em::INTERVAL), Some("1"));
    assert_eq!(rec.text_of(em::OCCURRENCES), Some("4"));
    assert!(rec.text_of(em::DAY_OF_WEEK).is_some());
    assert_eq!(rec.text_of(ex_wbxml::tags::email2::FIRST_DAY_OF_WEEK), Some("0"));
}

#[tokio::test]
async fn meeting_response_from_the_inbox_up_to_14_1_answers_without_a_response_message() {
    use ex_wbxml::tags::meetingresponse as mr;
    let e = env().await;
    e.invite("Planning", false).await;
    let (cid, sid, _) = first_add(&e, "14.1", "Inbox").await;
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 1, vec![])])).await.xml();
    let res = r.find(mr::RESULT).unwrap();
    assert_eq!(res.text_of(mr::REQUEST_ID), Some(sid.as_str()));
    assert_eq!(res.text_of(mr::STATUS), Some("1"));
    let cal_id = res.text_of(mr::CAL_ID).expect("CalId").to_owned();
    // The calendar item is Bob's, accepted; its id is the one the device gets for the Calendar collection.
    let cal_folder = e.store.folder_by_role(e.bob, FolderRole::Calendar).await.unwrap();
    let items = e.store.items(e.bob, cal_folder.id).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].props["my_response"], "accepted");
    let ids = folder_ids(&e).await;
    assert_eq!(cal_id, format!("{}:{}", ids["Calendar"], cal_id.split_once(':').unwrap().1));
    // The request left the Inbox for Deleted Items; legacy answers send nothing and keep no draft.
    assert!(folder_subjects(&e, e.bob, FolderRole::Inbox).await.is_empty());
    assert_eq!(folder_subjects(&e, e.bob, FolderRole::DeletedItems).await.len(), 1);
    assert!(folder_subjects(&e, e.alice, FolderRole::Inbox).await.is_empty());
    assert!(folder_subjects(&e, e.bob, FolderRole::Drafts).await.is_empty());
    assert!(folder_subjects(&e, e.bob, FolderRole::SentItems).await.is_empty());
    // The same request again: the item is gone (2).
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 1, vec![])])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("2"));
    assert!(!r.find(mr::RESULT).unwrap().has(mr::CAL_ID));
    // From the Calendar: tentative (14.1 accepts calendar items), CalId stays the series/item id.
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&ids["Calendar"], &cal_id, 2, vec![])])).await.xml();
    let res = r.find(mr::RESULT).unwrap();
    assert_eq!((res.text_of(mr::STATUS), res.text_of(mr::CAL_ID)), (Some("1"), Some(cal_id.as_str())));
    assert_eq!(e.store.items(e.bob, cal_folder.id).await.unwrap()[0].props["my_response"], "tentative");
    // An InstanceId on a meeting that is not recurring is NoRecurrenceInCalendar (146) as that request's result.
    let inst = t(mr::INSTANCE_ID, "2027-01-01T10:00:00.000Z");
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&ids["Calendar"], &cal_id, 1, vec![inst])])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("146"));
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::REQUEST_ID), Some(cal_id.as_str()));
    // 14.0 does not take a calendar item (not a meeting request).
    let r = e.cmd_v("14.0", "MeetingResponse", &meeting_resp(vec![meeting_req(&ids["Calendar"], &cal_id, 2, vec![])])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("2"));
}

#[tokio::test]
async fn meeting_response_decline_has_no_calid_and_removes_the_calendar_item() {
    use ex_wbxml::tags::meetingresponse as mr;
    let e = env().await;
    e.invite("Planning", false).await;
    let (cid, sid, _) = first_add(&e, "14.1", "Inbox").await;
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 3, vec![])])).await.xml();
    let res = r.find(mr::RESULT).unwrap();
    assert_eq!(res.text_of(mr::STATUS), Some("1"));
    assert!(!res.has(mr::CAL_ID));
    assert!(folder_subjects(&e, e.bob, FolderRole::Inbox).await.is_empty());
    let cal_folder = e.store.folder_by_role(e.bob, FolderRole::Calendar).await.unwrap();
    assert!(e.store.items(e.bob, cal_folder.id).await.unwrap().is_empty());
    let deleted = folder_subjects(&e, e.bob, FolderRole::DeletedItems).await;
    assert_eq!(deleted.len(), 2, "the request and the calendar item: {deleted:?}");
}

#[tokio::test]
async fn meeting_response_16_sends_the_response_only_with_sendresponse() {
    use ex_wbxml::tags::meetingresponse as mr;
    let e = env().await;
    // Without SendResponse: answered, request moved (read), nothing sent.
    e.invite("One", false).await;
    let (cid, sid, _) = first_add(&e, "16.1", "Inbox").await;
    let r = e.cmd_v("16.1", "MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 1, vec![])])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("1"));
    assert!(r.find(mr::RESULT).unwrap().has(mr::CAL_ID));
    assert!(folder_subjects(&e, e.alice, FolderRole::Inbox).await.is_empty());
    assert!(folder_subjects(&e, e.bob, FolderRole::Drafts).await.is_empty());
    let deleted = e.store.folder_by_role(e.bob, FolderRole::DeletedItems).await.unwrap();
    let moved = e.store.items(e.bob, deleted.id).await.unwrap();
    assert!(moved.iter().all(|i| i.flags.contains(Flags::SEEN)), "the request is marked read before it is deleted");

    // With SendResponse (and a body): the organizer gets the response and Bob keeps a copy.
    e.invite("Two", false).await;
    let (cid, sid, _) = first_add(&e, "16.1", "Inbox").await;
    let send = Element::new(mr::SEND_RESPONSE).with(Element::new(ab::BODY).with(t(ab::TYPE, 1)).with(t(ab::DATA, "see you")));
    let r = e.cmd_v("16.1", "MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 2, vec![send])])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("1"));
    let got = folder_subjects(&e, e.alice, FolderRole::Inbox).await;
    assert_eq!(got, vec![("IPM.Schedule.Meeting.Resp.Tent".to_owned(), "Tentative: Two".to_owned())]);
    assert_eq!(folder_subjects(&e, e.bob, FolderRole::SentItems).await.len(), 1);

    // A SendResponse the schema allows but the parser refuses (a time that is no date) is status 2 with the request id.
    e.invite("Three", false).await;
    let (cid, sid, _) = first_add(&e, "16.1", "Inbox").await;
    let bad = Element::new(mr::SEND_RESPONSE).with(t(mr::PROPOSED_START_TIME, "2027-12-01T10:00"));
    let r = e.cmd_v("16.1", "MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 1, vec![bad])])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::REQUEST_ID), Some(sid.as_str()));
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("2"));
    assert_eq!(folder_subjects(&e, e.bob, FolderRole::Inbox).await.len(), 1, "the request stays");
}

#[tokio::test]
async fn meeting_response_validation_and_organizer() {
    use ex_wbxml::tags::meetingresponse as mr;
    let e = env().await;
    e.invite("Planning", false).await;
    let (cid, sid, _) = first_add(&e, "14.1", "Inbox").await;
    // An empty RequestId and a missing CollectionId are per-request status 2; the others are still answered.
    let nocol = Element::new(mr::REQUEST).with(t(mr::USER_RESPONSE, 1)).with(t(mr::REQUEST_ID, &sid));
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&cid, "", 1, vec![]), nocol, meeting_req(&cid, &sid, 1, vec![])])).await.xml();
    let st: Vec<_> = r.find_all(mr::RESULT).map(|x| x.text_of(mr::STATUS).unwrap().to_owned()).collect();
    assert_eq!(st, ["2", "2", "1"], "refused requests come first, then the processed ones");
    // A LongId (search result id) this server never handed out is status 2 and echoed as LongId.
    let long = Element::new(mr::REQUEST).with(t(mr::USER_RESPONSE, 1)).with(t(ex_wbxml::tags::search::LONG_ID, "AAAA"));
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![long])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(ex_wbxml::tags::search::LONG_ID), Some("AAAA"));
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("2"));
    // A 24 character InstanceId that is no date is InvalidDateTime (104), the only result; a wrong length breaks the
    // schema (validation reply: one Result, status 2, no ids), as does an InstanceId before 14.1.
    let bad = t(mr::INSTANCE_ID, "2027-12-01T10:00:00.00XZ");
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 1, vec![]), meeting_req(&cid, &sid, 1, vec![bad])])).await.xml();
    let results: Vec<_> = r.find_all(mr::RESULT).collect();
    assert_eq!(results.len(), 1);
    assert_eq!((results[0].text_of(mr::STATUS), results[0].text_of(mr::REQUEST_ID)), (Some("104"), None));
    assert!(results[0].has(mr::REQUEST_ID));
    for (ver, inst) in [("14.1", "20271201"), ("14.0", "2027-12-01T10:00:00.000Z"), ("12.1", "2027-12-01T10:00:00.000Z")] {
        let r = e.cmd_v(ver, "MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 1, vec![t(mr::INSTANCE_ID, inst)])])).await.xml();
        let res = r.find(mr::RESULT).unwrap();
        assert_eq!((res.text_of(mr::STATUS), res.has(mr::REQUEST_ID)), (Some("2"), false), "{ver}");
    }
    // The same for a wrong UserResponse, a duplicate element and SendResponse before 16.0.
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 4, vec![])])).await.xml();
    assert!(!r.find(mr::RESULT).unwrap().has(mr::REQUEST_ID));
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 1, vec![Element::new(mr::SEND_RESPONSE)])])).await.xml();
    assert!(!r.find(mr::RESULT).unwrap().has(mr::REQUEST_ID));
    // The organizer cannot answer her own meeting: 4 up to 14.1 (LegacyRespond), 2 from 16.0 (Entities).
    let ids = {
        let r = e.send(Env::post_req("alice@example.com", "FolderSync", "14.1", "DEVA", Some(&foldersync("0")))).await.xml();
        folder_map(&r)
    };
    let acal = e.store.folder_by_role(e.alice, FolderRole::Calendar).await.unwrap();
    let mine = e.store.items(e.alice, acal.id).await.unwrap().remove(0);
    let post = |ver: &str, body: Element| Env::post_req("alice@example.com", "MeetingResponse", ver, "DEVA", Some(&body));
    // The device must know the item: sync the calendar once.
    let mut c = Env::post_req("alice@example.com", "Sync", "14.1", "DEVA", Some(&sync_req(vec![coll(0, &ids["Calendar"], vec![])])));
    let k = key_of(first_coll(&e.send(std::mem::replace(&mut c, Request::new(Body::empty()))).await.xml())).to_owned();
    let r = e.send(Env::post_req("alice@example.com", "Sync", "14.1", "DEVA", Some(&sync_req(vec![coll(&k, &ids["Calendar"], vec![t(a::GET_CHANGES, 1)])])))).await.xml();
    let sid = first_coll(&r).find(a::COMMANDS).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
    let _ = mine;
    let r = e.send(post("14.1", meeting_resp(vec![meeting_req(&ids["Calendar"], &sid, 1, vec![])]))).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("4"));
    let r = e.send(post("16.1", meeting_resp(vec![meeting_req(&ids["Calendar"], &sid, 1, vec![])]))).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("2"));
}

#[tokio::test]
async fn meeting_response_for_one_occurrence_of_a_series() {
    use ex_wbxml::tags::meetingresponse as mr;
    let e = env().await;
    e.invite("Weekly", true).await;
    let (cid, sid, _) = first_add(&e, "16.1", "Inbox").await;
    // Accept the series from the request first (so Bob has the calendar item).
    let r = e.cmd_v("16.1", "MeetingResponse", &meeting_resp(vec![meeting_req(&cid, &sid, 1, vec![])])).await.xml();
    let cal_id = r.find(mr::RESULT).unwrap().text_of(mr::CAL_ID).unwrap().to_owned();
    let ccid = folder_ids(&e).await["Calendar"].clone();
    let day = (chrono::Utc::now() + chrono::Duration::days(2) + chrono::Duration::days(7)).date_naive();
    let inst = |d: chrono::NaiveDate| t(mr::INSTANCE_ID, format!("{d}T10:00:00.000Z"));
    // Decline the second occurrence: the series stays, the occurrence carries the answer; CalId is the series.
    let send = Element::new(mr::SEND_RESPONSE);
    let r = e.cmd_v("16.1", "MeetingResponse", &meeting_resp(vec![meeting_req(&ccid, &cal_id, 3, vec![inst(day), send])])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("1"));
    let cal_folder = e.store.folder_by_role(e.bob, FolderRole::Calendar).await.unwrap();
    let item = e.store.items(e.bob, cal_folder.id).await.unwrap().remove(0);
    assert_eq!(item.props["my_response"], "accepted");
    assert_eq!(item.props["exceptions"].as_array().map(Vec::len), Some(1), "{}", item.props);
    assert_eq!(folder_subjects(&e, e.alice, FolderRole::Inbox).await.iter().filter(|(c, _)| c.ends_with("Resp.Neg")).count(), 1);
    // An instance that is not an occurrence is 2.
    let off = day + chrono::Duration::days(1);
    let r = e.cmd_v("16.1", "MeetingResponse", &meeting_resp(vec![meeting_req(&ccid, &cal_id, 1, vec![inst(off)])])).await.xml();
    assert_eq!(r.find(mr::RESULT).unwrap().text_of(mr::STATUS), Some("2"));
}

// ---------------------------------------------------------------------- hierarchy change detection

// Only a changed
// name, parent or hidden state is a hierarchy change; any other folder property write (a MAPI client's) is not.
#[tokio::test]
async fn foldersync_updates_only_for_name_parent_or_hidden_changes() {
    let e = env().await;
    let top = e.store.folder_by_role(e.bob, FolderRole::MsgFolderRoot).await.unwrap();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let ids = folder_ids(&e).await;
    let r = e.cmd("FolderSync", &foldersync("0")).await.xml();
    let key = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    // A MAPI-like folder change (class write, hidden flag flipped back and forth for a folder the client never saw).
    e.store.set_folder_class(e.bob, inbox.id, &inbox.folder_class).await.unwrap();
    // The Sync of any collection is not answered with status 12 and FolderSync reports nothing.
    let s = e.cmd("Sync", &sync_req(vec![coll(0, &ids["Inbox"], vec![])])).await.xml();
    assert_eq!(s.text_of(a::STATUS), None, "no hierarchy change, no status 12");
    let r = e.cmd("FolderSync", &foldersync(&key)).await.xml();
    assert_eq!(r.find(fh::CHANGES).unwrap().text_of(fh::COUNT), Some("0"));
    assert_eq!(r.text_of(fh::SYNC_KEY), Some(key.as_str()));
    // A rename is an Update.
    e.store.update_folder(e.bob, inbox.id, Some("Posteingang"), None).await.unwrap();
    let s = e.cmd("Sync", &sync_req(vec![coll(0, &ids["Inbox"], vec![])])).await.xml();
    assert_eq!(s.text_of(a::STATUS), Some("12"));
    let r = e.cmd("FolderSync", &foldersync(&key)).await.xml();
    let upd: Vec<_> = r.find(fh::CHANGES).unwrap().find_all(fh::UPDATE).collect();
    assert_eq!(upd.len(), 1);
    assert_eq!(upd[0].text_of(fh::DISPLAY_NAME), Some("Posteingang"));
    // The client is now up to date: another property write is again no change.
    let key2 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    e.store.set_folder_class(e.bob, inbox.id, &inbox.folder_class).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key2)).await.xml();
    assert_eq!(r.find(fh::CHANGES).unwrap().text_of(fh::COUNT), Some("0"));
    // A moved folder is an Update too.
    let sub = e.store.create_folder(e.bob, top.id, "Sub", "IPF.Note").await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key2)).await.xml();
    let key3 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    assert_eq!(r.find(fh::CHANGES).unwrap().find_all(fh::ADD).count(), 1);
    e.store.update_folder(e.bob, sub.id, None, Some(inbox.id)).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key3)).await.xml();
    assert_eq!(r.find(fh::CHANGES).unwrap().find_all(fh::UPDATE).count(), 1);
    // A hidden folder the client never heard of is not announced; revealing it is an Add (RSS Feeds, Conversation History).
    let rss = e.store.create_folder(e.bob, top.id, "RSS Feeds", "IPF.Note.OutlookHomepage").await.unwrap();
    e.store.set_folder_hidden(e.bob, rss.id, true).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key3)).await.xml();
    let key4 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let r = e.cmd("FolderSync", &foldersync(&key4)).await.xml();
    assert!(!folder_map(&r).contains_key("RSS Feeds"));
    e.store.set_folder_hidden(e.bob, rss.id, false).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&key4)).await.xml();
    assert!(folder_map(&r).contains_key("RSS Feeds"));
}

// ---------------------------------------------------------------------- lab-compared command details
// (tests/live/eas_compare_ext.py: the same requests against the lab Exchange)

fn rr_req(to: &[&str], options: Vec<Element>) -> Element {
    let mut r = Element::new(rr::RESOLVE_RECIPIENTS);
    for x in to {
        r.push(t(rr::TO, x));
    }
    if !options.is_empty() {
        r.push(Element::new(rr::OPTIONS).with_all(options));
    }
    r
}

#[tokio::test]
async fn resolve_recipients_options_follow_the_lab() {
    let e = env().await;
    // Schema violations are the command's Status 5: bad numbers, an empty To, two Options, a bad time window.
    let bad: Vec<(Vec<&str>, Vec<Element>)> = vec![
        (vec!["alice@example.com"], vec![t(rr::CERTIFICATE_RETRIEVAL, 4)]),
        (vec!["alice@example.com"], vec![t(rr::MAX_CERTIFICATES, 99999)]),
        (vec![""], vec![]),
        (vec![], vec![]),
        (vec!["alice@example.com"], vec![Element::new(rr::AVAILABILITY).with(t(rr::START_TIME, "x"))]),
        (
            vec!["alice@example.com"],
            vec![Element::new(rr::AVAILABILITY).with(t(rr::START_TIME, "2027-12-02T08:00:00.000Z")).with(t(rr::END_TIME, "2027-12-01T08:00:00.000Z"))],
        ),
        (
            vec!["alice@example.com"],
            vec![Element::new(rr::AVAILABILITY).with(t(rr::START_TIME, "2027-01-01T00:00:00.000Z")).with(t(rr::END_TIME, "2029-01-01T00:00:00.000Z"))],
        ),
    ];
    for (to, opts) in bad {
        let r = e.cmd("ResolveRecipients", &rr_req(&to, opts)).await.xml();
        assert_eq!((r.text_of(rr::STATUS), r.children.len()), (Some("5"), 1));
    }
    let two = rr_req(&["alice@example.com"], vec![t(rr::MAX_AMBIGUOUS_RECIPIENTS, 1)]).with(Element::new(rr::OPTIONS).with(t(rr::MAX_AMBIGUOUS_RECIPIENTS, 2)));
    assert_eq!(e.cmd("ResolveRecipients", &two).await.xml().text_of(rr::STATUS), Some("5"));

    // The To text is echoed as sent; matching ignores the padding.
    let r = e.cmd("ResolveRecipients", &rr_req(&["  alice@example.com  "], vec![])).await.xml();
    let resp = r.find(rr::RESPONSE).unwrap();
    assert_eq!((resp.text_of(rr::TO), resp.text_of(rr::STATUS)), (Some("  alice@example.com  "), Some("1")));

    // An ambiguous name: all listed (2), or only MaxAmbiguousRecipients of them with RecipientCount of all (3);
    // none listed is "not found" (4).
    let ambiguous = |max: Option<i64>| rr_req(&["@example"], max.map(|m| vec![t(rr::MAX_AMBIGUOUS_RECIPIENTS, m)]).unwrap_or_default());
    let r = e.cmd("ResolveRecipients", &ambiguous(None)).await.xml();
    let resp = r.find(rr::RESPONSE).unwrap();
    assert_eq!((resp.text_of(rr::STATUS), resp.text_of(rr::RECIPIENT_COUNT)), (Some("2"), Some("2")));
    assert_eq!(resp.find_all(rr::RECIPIENT).count(), 2);
    let r = e.cmd("ResolveRecipients", &ambiguous(Some(1))).await.xml();
    let resp = r.find(rr::RESPONSE).unwrap();
    assert_eq!((resp.text_of(rr::STATUS), resp.text_of(rr::RECIPIENT_COUNT)), (Some("3"), Some("2")));
    assert_eq!(resp.find_all(rr::RECIPIENT).count(), 1);
    let r = e.cmd("ResolveRecipients", &ambiguous(Some(0))).await.xml();
    let resp = r.find(rr::RESPONSE).unwrap();
    assert_eq!((resp.text_of(rr::STATUS), resp.has(rr::RECIPIENT_COUNT)), (Some("4"), false));

    // Picture (no photos: 173), Certificates (none published: 7) and Availability (30 minute digits, 7 days by
    // default) follow the address, in that order, for an exact match.
    let all = vec![
        Element::new(rr::PICTURE).with(t(rr::MAX_SIZE, 100)).with(t(rr::MAX_PICTURES, 1)),
        t(rr::CERTIFICATE_RETRIEVAL, 3),
        Element::new(rr::AVAILABILITY).with(t(rr::START_TIME, "2027-12-01T08:00:00.000Z")),
    ];
    let r = e.cmd("ResolveRecipients", &rr_req(&["alice@example.com"], all)).await.xml();
    let rec = r.find(rr::RESPONSE).unwrap().find(rr::RECIPIENT).unwrap();
    let order: Vec<_> = rec.children.iter().map(|c| c.tag).collect();
    assert_eq!(order, vec![rr::TYPE, rr::DISPLAY_NAME, rr::EMAIL_ADDRESS, rr::PICTURE, rr::CERTIFICATES, rr::AVAILABILITY]);
    assert_eq!(rec.find(rr::PICTURE).unwrap().text_of(rr::STATUS), Some("173"));
    assert_eq!(rec.find(rr::CERTIFICATES).unwrap().text_of(rr::STATUS), Some("7"));
    let av = rec.find(rr::AVAILABILITY).unwrap();
    assert_eq!(av.text_of(rr::STATUS), Some("1"));
    assert_eq!(av.text_of(rr::MERGED_FREE_BUSY).map(|m| (m.len(), m.chars().all(|c| c == '0'))), Some((7 * 48, true)));
}

#[tokio::test]
async fn gal_search_limits_and_picture_follow_the_lab() {
    use ex_wbxml::tags::{gal, search as sr};
    let e = env().await;
    let q = |query: &str, opts: Vec<Element>| {
        Element::new(sr::SEARCH).with(Element::new(sr::STORE).with(t(sr::NAME, "GAL")).with(t(sr::QUERY, query)).with(Element::new(sr::OPTIONS).with_all(opts)))
    };
    let result_count = |r: &Element| r.path(&[sr::RESPONSE, sr::STORE]).unwrap().find_all(sr::RESULT).filter(|x| x.has(sr::PROPERTIES)).count();
    // MinGALSearchLength is 4: shorter queries answer an empty result, not an error.
    for short in ["a", "ali", "ALI"] {
        let r = e.cmd("Search", &q(short, vec![t(sr::RANGE, "0-9")])).await.xml();
        assert_eq!(r.path(&[sr::RESPONSE, sr::STORE, sr::STATUS]).and_then(|s| s.as_str()), Some("1"));
        assert_eq!(result_count(&r), 0, "{short}");
    }
    // More than 256 characters is a protocol error.
    let r = e.cmd("Search", &q(&"a".repeat(257), vec![t(sr::RANGE, "0-9")])).await.xml();
    assert_eq!(r.path(&[sr::RESPONSE, sr::STORE, sr::STATUS]).and_then(|s| s.as_str()), Some("2"));
    // A range starting at MaxGALSearchResults (100) finds nothing.
    let r = e.cmd("Search", &q("alic", vec![t(sr::RANGE, "100-109")])).await.xml();
    assert_eq!(result_count(&r), 0);
    // Picture: a NoPicture status (173) after the properties of every result; a non-number is a protocol error.
    let pic = Element::new(sr::PICTURE).with(t(sr::MAX_SIZE, 100)).with(t(sr::MAX_PICTURES, 2));
    let r = e.cmd("Search", &q("alic", vec![t(sr::RANGE, "0-9"), pic])).await.xml();
    let props = r.path(&[sr::RESPONSE, sr::STORE]).unwrap().find(sr::RESULT).unwrap().find(sr::PROPERTIES).unwrap();
    assert_eq!(props.children.last().map(|c| c.tag), Some(gal::PICTURE));
    assert_eq!(props.find(gal::PICTURE).unwrap().text_of(gal::STATUS), Some("173"));
    let bad = Element::new(sr::PICTURE).with(t(sr::MAX_SIZE, "big"));
    let r = e.cmd("Search", &q("alic", vec![bad])).await.xml();
    assert_eq!(r.path(&[sr::RESPONSE, sr::STORE, sr::STATUS]).and_then(|s| s.as_str()), Some("2"));
}

#[tokio::test]
async fn item_operations_details_follow_the_lab() {
    use ex_wbxml::tags::search::LONG_ID;
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let (_, c) = prime(&e, &inbox_id, vec![]).await;
    let ad = c.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().find(a::APPLICATION_DATA).unwrap().clone();
    let fr = ad.find(ab::ATTACHMENTS).unwrap().find(ab::ATTACHMENT).unwrap().text_of(ab::FILE_REFERENCE).unwrap().to_owned();
    let io_req = |ops: Vec<Element>| Element::new(io::ITEM_OPERATIONS).with_all(ops);
    let fetch = |children: Vec<Element>| Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with_all(children);
    let first = |r: &Element, tag| r.find(io::RESPONSE).unwrap().find(tag).unwrap().clone();
    let sid = format!("{inbox_id}:1");

    // A Fetch without Store breaks the schema: the whole command is status 2.
    let r = e.cmd("ItemOperations", &io_req(vec![Element::new(io::FETCH).with(t(a::COLLECTION_ID, &inbox_id)).with(t(a::SERVER_ID, &sid))])).await.xml();
    assert_eq!((r.text_of(io::STATUS), r.has(io::RESPONSE)), (Some("2"), false));
    // More than 100 operations: status 11 and no Response.
    let many: Vec<Element> = (0..101).map(|_| fetch(vec![t(a::COLLECTION_ID, &inbox_id), t(a::SERVER_ID, &sid)])).collect();
    let r = e.cmd("ItemOperations", &io_req(many)).await.xml();
    assert_eq!((r.text_of(io::STATUS), r.has(io::RESPONSE)), (Some("11"), false));

    // Missing id halves: status 2 and the half that was sent; unknown item: 6 with both.
    let r = e.cmd("ItemOperations", &io_req(vec![fetch(vec![t(a::SERVER_ID, &sid)])])).await.xml();
    let f = first(&r, io::FETCH);
    assert_eq!((f.text_of(io::STATUS), f.text_of(a::SERVER_ID), f.has(a::COLLECTION_ID)), (Some("2"), Some(sid.as_str()), false));
    let missing = format!("{inbox_id}:999");
    let r = e.cmd("ItemOperations", &io_req(vec![fetch(vec![t(a::COLLECTION_ID, &inbox_id), t(a::SERVER_ID, &missing)])])).await.xml();
    let f = first(&r, io::FETCH);
    assert_eq!((f.text_of(io::STATUS), f.text_of(a::COLLECTION_ID), f.text_of(a::SERVER_ID)), (Some("6"), Some(inbox_id.as_str()), Some(missing.as_str())));

    // A LongId fetch answers with the LongId in place of CollectionId and ServerId; a corrupt one is 6 with the LongId.
    let r = e.cmd("ItemOperations", &io_req(vec![fetch(vec![t(LONG_ID, &sid)])])).await.xml();
    let f = first(&r, io::FETCH);
    assert_eq!(f.text_of(io::STATUS), Some("1"), "{}", f.to_xml());
    let order: Vec<_> = f.children.iter().map(|c| c.tag).collect();
    assert_eq!(order, vec![io::STATUS, LONG_ID, a::CLASS, io::PROPERTIES]);
    let r = e.cmd("ItemOperations", &io_req(vec![fetch(vec![t(LONG_ID, "garbage")])])).await.xml();
    let f = first(&r, io::FETCH);
    assert_eq!((f.text_of(io::STATUS), f.text_of(LONG_ID)), (Some("6"), Some("garbage")));
    // A LongId together with CollectionId is a request error.
    let r = e.cmd("ItemOperations", &io_req(vec![fetch(vec![t(LONG_ID, &sid), t(a::COLLECTION_ID, &inbox_id)])])).await.xml();
    assert_eq!(first(&r, io::FETCH).text_of(io::STATUS), Some("2"));

    // Attachment fetch statuses: malformed reference 15, unknown 6, bad range 8; each repeats the reference.
    let by_ref = |reference: &str, range: Option<&str>| {
        let mut ch = vec![t(ab::FILE_REFERENCE, reference)];
        if let Some(r) = range {
            ch.push(Element::new(io::OPTIONS).with(t(io::RANGE, r)));
        }
        io_req(vec![fetch(ch)])
    };
    for (reference, range, want) in [("bogus", None, "15"), ("x", None, "15"), ("99:99:0", None, "6"), (fr.as_str(), Some("5-2"), "8"), (fr.as_str(), Some("100-200"), "8")] {
        let r = e.cmd("ItemOperations", &by_ref(reference, range)).await.xml();
        let f = first(&r, io::FETCH);
        assert_eq!((f.text_of(io::STATUS), f.text_of(ab::FILE_REFERENCE)), (Some(want), Some(reference)), "{reference} {range:?}");
    }

    // EmptyFolderContents: an unknown folder is 6 (with the id), a missing id or bad Options 2.
    let empty = |ch: Vec<Element>| io_req(vec![Element::new(io::EMPTY_FOLDER_CONTENTS).with_all(ch)]);
    let r = e.cmd("ItemOperations", &empty(vec![t(a::COLLECTION_ID, "999999")])).await.xml();
    let f = first(&r, io::EMPTY_FOLDER_CONTENTS);
    assert_eq!((f.text_of(io::STATUS), f.text_of(a::COLLECTION_ID)), (Some("6"), Some("999999")));
    let r = e.cmd("ItemOperations", &empty(vec![])).await.xml();
    let f = first(&r, io::EMPTY_FOLDER_CONTENTS);
    assert_eq!((f.text_of(io::STATUS), f.has(a::COLLECTION_ID)), (Some("2"), false));
    let r = e.cmd("ItemOperations", &empty(vec![t(a::COLLECTION_ID, &ids["Deleted Items"]), Element::new(io::OPTIONS).with(t(io::RANGE, "0-1"))])).await.xml();
    assert_eq!(first(&r, io::EMPTY_FOLDER_CONTENTS).text_of(io::STATUS), Some("2"));
    // DocumentLibrary without a LinkId is 2.
    let doc = io_req(vec![Element::new(io::FETCH).with(t(io::STORE, "DocumentLibrary"))]);
    let r = e.cmd("ItemOperations", &doc).await.xml();
    assert_eq!(first(&r, io::FETCH).text_of(io::STATUS), Some("2"));
}

#[tokio::test]
async fn small_command_validation_follows_the_lab() {
    use ex_wbxml::tags::validatecert as vc;
    let e = env().await;
    // ValidateCert: Certificates is required and neither list may be empty; an empty request is Status 1.
    let junk = || Element::opaque(vc::CERTIFICATE, vec![0x30u8, 0x03, 0x02, 0x01, 0x01]);
    for bad in [
        Element::new(vc::VALIDATE_CERT).with(Element::new(vc::CERTIFICATES)),
        Element::new(vc::VALIDATE_CERT).with(Element::new(vc::CERTIFICATE_CHAIN).with(junk())),
        Element::new(vc::VALIDATE_CERT).with(Element::new(vc::CERTIFICATES).with(junk())).with(t(vc::CHECK_CRL, 2)),
    ] {
        let r = e.cmd("ValidateCert", &bad).await.xml();
        assert_eq!((r.text_of(vc::STATUS), r.children.len()), (Some("2"), 1));
    }
    let r = e.cmd("ValidateCert", &Element::new(vc::VALIDATE_CERT)).await.xml();
    assert_eq!((r.text_of(vc::STATUS), r.children.len()), (Some("1"), 1));

    // Provision: Policies holds one Policy.
    let pol = || Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML"));
    let two = Element::new(pr::PROVISION).with(Element::new(pr::POLICIES).with(pol()).with(pol()));
    assert_eq!(e.cmd("Provision", &two).await.xml().text_of(pr::STATUS), Some("2"));

    // MoveItems: an empty id breaks the schema.
    let mv_req = |s: &str, f: &str, d: &str| Element::new(mv::MOVE_ITEMS).with(Element::new(mv::MOVE).with(t(mv::SRC_MSG_ID, s)).with(t(mv::SRC_FLD_ID, f)).with(t(mv::DST_FLD_ID, d)));
    let r = e.cmd("MoveItems", &mv_req("", "", "")).await.xml();
    let resp = r.find(mv::RESPONSE).unwrap();
    assert_eq!((resp.text_of(mv::STATUS), resp.has(mv::SRC_MSG_ID)), (Some("5"), false));

    // GetItemEstimate: a FilterType outside 0..=8 is the schema error (103 from 14.0).
    let ids = folder_ids(&e).await;
    let gie = |filter: i64| {
        Element::new(ge::GET_ITEM_ESTIMATE).with(Element::new(ge::COLLECTIONS).with(
            Element::new(ge::COLLECTION).with(t(a::SYNC_KEY, "1")).with(t(ge::COLLECTION_ID, &ids["Inbox"])).with(Element::new(a::OPTIONS).with(t(a::FILTER_TYPE, filter))),
        ))
    };
    let r = e.cmd("GetItemEstimate", &gie(9)).await.xml();
    assert_eq!(r.find(ge::RESPONSE).unwrap().text_of(ge::STATUS), Some("103"));
}

// ---------------------------------------------------------------------- ItemOperations Fetch options (lab 14.1)

const FETCH_TEXT: &str = "hello zebrafish67684 body text for the search";
const FETCH_HTML: &str = "<html><body><p>hello <b>zebrafish</b> world, html body for the cap</p></body></html>";

/// Fetches message 1 of the Inbox with the given `Options` children and returns the answer.
async fn fetch_with(e: &Env, inbox_id: &str, options: Vec<Element>) -> Element {
    let mut f = Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(a::COLLECTION_ID, inbox_id)).with(t(a::SERVER_ID, format!("{inbox_id}:1")));
    if !options.is_empty() {
        f.push(Element::new(io::OPTIONS).with_all(options));
    }
    e.cmd("ItemOperations", &Element::new(io::ITEM_OPERATIONS).with(f)).await.xml()
}

fn pref(typ: u8, trunc: Option<u32>, all_or_none: bool) -> Element {
    let mut p = Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, typ));
    if let Some(n) = trunc {
        p.push(t(ab::TRUNCATION_SIZE, n));
    }
    if all_or_none {
        p.push(t(ab::ALL_OR_NONE, 1));
    }
    p
}

/// (Type, EstimatedDataSize, Truncated, Data) of the fetched body.
fn body_of(r: &Element) -> (String, String, bool, Option<String>) {
    let props = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().find(io::PROPERTIES).unwrap();
    let b = props.find(ab::BODY).expect("a Body");
    (b.text_of(ab::TYPE).unwrap().into(), b.text_of(ab::ESTIMATED_DATA_SIZE).unwrap().into(), b.has(ab::TRUNCATED), b.text_of(ab::DATA).map(str::to_owned))
}

async fn fetch_env(raw: &[u8]) -> (Env, String) {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, raw, Flags::default(), &[], None).await.unwrap();
    let (_, _) = prime(&e, &inbox_id, vec![]).await;
    (e, inbox_id)
}

// Every answer below is the lab's
// (Exchange SE 15.2.2562.57, ItemOperations Fetch of a 45 character text message, 14.1).
#[tokio::test]
async fn item_operations_fetch_text_body_truncation_follows_the_lab() {
    let raw = format!("From: a@example.com\r\nTo: bob@example.com\r\nSubject: s\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{FETCH_TEXT}");
    let (e, inbox) = fetch_env(raw.as_bytes()).await;
    let s = |x: &str| x.to_owned();
    let data = Some(s(FETCH_TEXT));
    // Without a BodyPreference nothing is acceptable: the native type and size, Truncated, no Data.
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![]).await), (s("1"), s("45"), true, None));
    // The size of a text cut by the limit is the stored size (UTF-16 bytes); a limit equal to the length cuts too.
    for (limit, want) in [
        (0, (s("1"), s("90"), true, None)),
        (10, (s("1"), s("90"), true, Some(s("hello zebr")))),
        (45, (s("1"), s("90"), true, data.clone())),
        (46, (s("1"), s("45"), false, data.clone())),
        (1000, (s("1"), s("45"), false, data.clone())),
    ] {
        assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(1, Some(limit), false)]).await), want, "limit {limit}");
    }
    // AllOrNone: a body that does not fit is not offered in this type; here nothing else fits either.
    for limit in [0, 10] {
        assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(1, Some(limit), true)]).await), (s("1"), s("45"), true, None), "aon {limit}");
    }
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(1, Some(100), true)]).await), (s("1"), s("45"), false, data.clone()));
    // HTML requested of a text message: a cut HTML reports the original size, a whole one its own length.
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(2, Some(5), false)]).await), (s("2"), s("45"), true, Some(s("<html"))));
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(2, Some(0), false)]).await), (s("2"), s("45"), true, None));
    let whole = body_of(&fetch_with(&e, &inbox, vec![pref(2, None, true)]).await);
    assert_eq!((whole.0.as_str(), whole.2), ("2", false));
    assert_eq!(whole.1, whole.3.as_ref().unwrap().len().to_string());
    // An HTML that does not fit whole with AllOrNone is not served; the text body is announced, not served.
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(2, Some(100), true)]).await), (s("1"), s("45"), true, None));
    // MIME: a Fetch has no MIMETruncation, the whole converted message comes whatever the preference says. Exchange
    // serves BodyUtility.ConvertItemToMime (ItemToMimeConverter), not the stored stream: resolved addresses, the
    // thread headers and the item's body in the converter's form.
    let (mtyp, _, mtrunc, mdata) = body_of(&fetch_with(&e, &inbox, vec![t(a::MIME_SUPPORT, 2), pref(4, Some(10), false)]).await);
    let mime = mdata.as_deref().expect("MIME data");
    assert_eq!((mtyp.as_str(), mtrunc), ("4", false));
    assert!(mime.contains("Subject: s\r\n"), "{mime}");
    assert!(mime.contains("Thread-Topic: s\r\n") && mime.contains("Thread-Index: "), "{mime}");
    assert!(mime.contains("Content-Type: text/plain; charset=\"us-ascii\"\r\nMIME-Version: 1.0\r\n\r\n"), "{mime}");
    assert!(mime.contains("\r\n\r\nhello zebrafish67684 body text for the search\r\n"), "{mime}");
    // The Preview element does not change the body.
    let mut p = pref(1, None, false);
    p.push(t(ab::PREVIEW, 5));
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![p]).await), (s("1"), s("45"), false, data));
}

#[tokio::test]
async fn item_operations_fetch_html_body_truncation_follows_the_lab() {
    let raw = format!("From: a@example.com\r\nTo: bob@example.com\r\nSubject: s\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{FETCH_HTML}");
    let (e, inbox) = fetch_env(raw.as_bytes()).await;
    let stored = FETCH_HTML.len().to_string();
    let plain = "hello zebrafish world, html body for the cap";
    // No preference: the native HTML type with the stored size.
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![]).await), ("2".into(), stored.clone(), true, None));
    // Text of an HTML message: cut text reports the stored HTML size, whole text its own length.
    let r = body_of(&fetch_with(&e, &inbox, vec![pref(1, Some(20), false)]).await);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2, r.3.as_deref()), ("1", stored.as_str(), true, Some("hello zebrafish worl")));
    let r = body_of(&fetch_with(&e, &inbox, vec![pref(1, Some(0), false)]).await);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2, r.3), ("1", stored.as_str(), true, None));
    let r = body_of(&fetch_with(&e, &inbox, vec![pref(1, Some(1000), false)]).await);
    assert_eq!((r.0.as_str(), r.2, r.3.as_deref().map(str::trim)), ("1", false, Some(plain)));
    assert_eq!(r.1, r.3.unwrap().len().to_string());
    // AllOrNone text that does not fit falls back to the native HTML, announced without data.
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(1, Some(5), true)]).await), ("2".into(), stored.clone(), true, None));
    // HTML cut short of its original size reports the original size and is Truncated.
    let r = body_of(&fetch_with(&e, &inbox, vec![pref(2, Some(20), false)]).await);
    assert_eq!((r.0.as_str(), r.1.as_str(), r.2, r.3.map(|d| d.len())), ("2", stored.as_str(), true, Some(20)));
    // The first type of the native/lower/higher order that the client lists wins, not the order of its preferences.
    let r = body_of(&fetch_with(&e, &inbox, vec![pref(1, Some(10), false), pref(2, Some(10), false)]).await);
    assert_eq!((r.0.as_str(), r.2, r.3.map(|d| d.len())), ("2", true, Some(10)));
}

#[tokio::test]
async fn item_operations_fetch_schema_follows_the_lab() {
    use ex_wbxml::tags::tasks;
    let raw = format!("From: a@example.com\r\nTo: bob@example.com\r\nSubject: schema\r\nContent-Type: text/plain\r\n\r\n{FETCH_TEXT}");
    let (e, inbox) = fetch_env(raw.as_bytes()).await;
    let schema = |tags: &[ex_wbxml::Tag]| Element::new(io::SCHEMA).with_all(tags.iter().map(|g| Element::new(*g)));
    let props = |r: &Element| -> Vec<ex_wbxml::Tag> { r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().find(io::PROPERTIES).unwrap().children.iter().map(|c| c.tag).collect() };
    // Only the listed properties come, in the order of Exchange's schema and not of the request.
    let r = fetch_with(&e, &inbox, vec![schema(&[em::SUBJECT])]).await;
    assert_eq!(props(&r), vec![em::SUBJECT]);
    let r = fetch_with(&e, &inbox, vec![schema(&[em::READ, em::IMPORTANCE, em::SUBJECT])]).await;
    assert_eq!(props(&r), vec![em::SUBJECT, em::IMPORTANCE, em::READ]);
    // Body is a property like the others: it needs listing, and then follows the BodyPreference.
    let r = fetch_with(&e, &inbox, vec![schema(&[ab::BODY]), pref(1, Some(10), false)]).await;
    assert_eq!(props(&r), vec![ab::BODY]);
    assert_eq!(body_of(&r), ("1".into(), "90".into(), true, Some("hello zebr".into())));
    let r = fetch_with(&e, &inbox, vec![schema(&[ab::BODY])]).await;
    assert_eq!(body_of(&r), ("1".into(), "45".into(), true, None));
    let r = fetch_with(&e, &inbox, vec![schema(&[em::SUBJECT]), pref(1, None, false)]).await;
    assert_eq!(props(&r), vec![em::SUBJECT]);
    // A property of another class is valid and matches nothing in a mail.
    let r = fetch_with(&e, &inbox, vec![schema(&[cal::SUBJECT])]).await;
    assert_eq!(r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().text_of(io::STATUS), Some("1"));
    assert!(props(&r).is_empty());
    // Several Schema elements add up.
    let r = fetch_with(&e, &inbox, vec![schema(&[em::SUBJECT]), schema(&[em::TO])]).await;
    assert_eq!(props(&r), vec![em::TO, em::SUBJECT]);
    // Without a Schema everything comes.
    let all = props(&fetch_with(&e, &inbox, vec![pref(1, None, false)]).await);
    assert!(all.contains(&em::FROM) && all.contains(&ab::BODY) && all.contains(&em::SUBJECT));

    // Whole-command errors: an empty Schema, a property of a class the schema does not know, Options twice, a bad
    // body type or size, MIMESupport out of range, an element Options does not have.
    let status = |r: &Element| r.text_of(io::STATUS).map(str::to_owned);
    for bad in [
        vec![Element::new(io::SCHEMA)],
        vec![schema(&[tasks::SUBJECT])],
        vec![pref(9, None, false)],
        vec![Element::new(ab::BODY_PREFERENCE)],
        vec![Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 1)).with(t(ab::TRUNCATION_SIZE, "abc"))],
        vec![Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 1)).with(t(ab::TRUNCATION_SIZE, "-5"))],
        vec![t(a::MIME_SUPPORT, 3)],
        vec![t(a::TRUNCATION, 4)],
        vec![t(a::FILTER_TYPE, 1)],
    ] {
        assert_eq!(status(&fetch_with(&e, &inbox, bad).await), Some("2".into()));
    }
    let twice = Element::new(io::FETCH)
        .with(t(io::STORE, "Mailbox"))
        .with(t(a::COLLECTION_ID, &inbox))
        .with(t(a::SERVER_ID, format!("{inbox}:1")))
        .with(Element::new(io::OPTIONS).with(pref(1, None, false)))
        .with(Element::new(io::OPTIONS).with(pref(1, None, false)));
    assert_eq!(status(&e.cmd("ItemOperations", &Element::new(io::ITEM_OPERATIONS).with(twice)).await.xml()), Some("2".into()));
    // The same property twice in a Schema is a server error (the dictionary Add of the options parser).
    let r = fetch_with(&e, &inbox, vec![schema(&[em::SUBJECT, em::SUBJECT])]).await;
    assert_eq!((status(&r), r.has(io::RESPONSE)), (Some("110".into()), false));
    // The same body type twice is status 2 of that Fetch, with its ids.
    let r = fetch_with(&e, &inbox, vec![pref(1, None, false), pref(1, Some(5), false)]).await;
    assert_eq!(status(&r), Some("1".into()));
    let f = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap();
    assert_eq!((f.text_of(io::STATUS), f.text_of(a::COLLECTION_ID), f.has(io::PROPERTIES)), (Some("2"), Some(inbox.as_str()), false));
}

// ---------------------------------------------------------------------- BodyPreference Type 3 (RTF)

/// (Type, EstimatedDataSize, Truncated, decoded Data) of a fetched body.
fn rtf_body(r: &Element) -> (String, String, bool, Vec<u8>) {
    use base64::Engine;
    let (typ, est, cut, data) = body_of(r);
    let bytes = base64::engine::general_purpose::STANDARD.decode(data.unwrap_or_default()).unwrap();
    (typ, est, cut, bytes)
}

// The numbers are the lab's for the same 45 character text body (Type 3, 14.1): a whole body is 368 base64 characters
// of a 274 byte LZFu stream (raw size 380); a limit cuts the compressed bytes before the encoding and the size of a
// cut body is the stored text size (90).
#[tokio::test]
async fn item_operations_fetch_rtf_body_follows_the_lab() {
    let raw = format!("From: a@example.com\r\nTo: bob@example.com\r\nSubject: s\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{FETCH_TEXT}");
    let (e, inbox) = fetch_env(raw.as_bytes()).await;
    let s = |x: &str| x.to_owned();
    let (typ, est, cut, bytes) = rtf_body(&fetch_with(&e, &inbox, vec![pref(3, None, false)]).await);
    assert_eq!((typ.as_str(), cut), ("3", false));
    assert_eq!(&bytes[8..12], b"LZFu");
    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 380, "raw RTF size");
    assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize, bytes.len() - 4);
    assert_eq!(est, "368");
    // A limit: the first N compressed bytes, the stored size, Truncated only when the size exceeds the limit.
    let r = fetch_with(&e, &inbox, vec![pref(3, Some(50), false)]).await;
    let (typ, est, cut, bytes) = rtf_body(&r);
    assert_eq!((typ.as_str(), est.as_str(), cut, bytes.len()), ("3", "90", true, 50));
    let r = fetch_with(&e, &inbox, vec![pref(3, Some(100), false)]).await;
    let (typ, est, cut, bytes) = rtf_body(&r);
    assert_eq!((typ.as_str(), est.as_str(), cut, bytes.len()), ("3", "90", false, 100));
    let r = fetch_with(&e, &inbox, vec![pref(3, Some(100_000), false)]).await;
    assert_eq!((body_of(&r).1, body_of(&r).2), (s("368"), false));
    // A limit of 0: the stored size and no data.
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(3, Some(0), false)]).await), (s("3"), s("45"), true, None));
    // AllOrNone that does not fit: nothing else is listed, so the native type is announced.
    assert_eq!(body_of(&fetch_with(&e, &inbox, vec![pref(3, Some(60), true)]).await), (s("1"), s("45"), true, None));
    // Text comes before RTF in the order of the types, whatever the order of the preferences.
    let r = fetch_with(&e, &inbox, vec![pref(3, None, false), pref(1, Some(10), false)]).await;
    assert_eq!(body_of(&r).0, "1");
}

#[tokio::test]
async fn sync_serves_an_rtf_body_of_an_html_message() {
    let raw = format!("From: a@example.com\r\nTo: bob@example.com\r\nSubject: s\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{FETCH_HTML}");
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, raw.as_bytes(), Flags::default(), &[], None).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &inbox_id, vec![])])).await.xml();
    let k = key_of(first_coll(&r));
    let opts = Element::new(a::OPTIONS).with(Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 3)));
    let r = e.cmd("Sync", &sync_req(vec![coll(&k, &inbox_id, vec![t(a::GET_CHANGES, 1), opts])])).await.xml();
    let ad = first_coll(&r).find(a::COMMANDS).unwrap().find(a::ADD).unwrap().find(a::APPLICATION_DATA).unwrap();
    let body = ad.find(ab::BODY).unwrap();
    use base64::Engine;
    let data = body.text_of(ab::DATA).expect("RTF data");
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
    assert_eq!((body.text_of(ab::TYPE), &bytes[8..12]), (Some("3"), &b"LZFu"[..]));
    assert_eq!(body.text_of(ab::ESTIMATED_DATA_SIZE), Some(data.len().to_string().as_str()));
    assert!(!body.has(ab::TRUNCATED));
}

// ---------------------------------------------------------------------- ghosting (Sync Change that omits properties)

/// Lab 14.1/16.1: without `Supported` every contact property a Change leaves out is
/// cleared except Body and Picture; with `Supported` (sync key 0) only the listed ones are; an empty date is a
/// conversion error (item status 6) that leaves the item alone; Supported on a calendar must list the required tags.
#[tokio::test]
async fn sync_change_ghosts_omitted_properties() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let add_data = || {
        Element::new(a::APPLICATION_DATA)
            .with(t(co::FILE_AS, "Ann"))
            .with(t(co::FIRST_NAME, "Ann"))
            .with(t(co::LAST_NAME, "Lee"))
            .with(t(co::MOBILE_PHONE_NUMBER, "555-0100"))
            .with(t(co::COMPANY_NAME, "Contoso"))
    };
    for supported in [None, Some(vec![co::MOBILE_PHONE_NUMBER])] {
        let e = env().await;
        let cid = folder_ids(&e).await["Contacts"].clone();
        let mut extra = vec![];
        if let Some(list) = &supported {
            extra.push(Element::new(a::SUPPORTED).with_all(list.iter().map(|x| Element::new(*x))));
        }
        let r = e.cmd("Sync", &sync_req(vec![coll(0, &cid, extra)])).await.xml();
        let key = key_of(first_coll(&r));
        let add = Element::new(a::COMMANDS).with(Element::new(a::ADD).with(t(a::CLIENT_ID, "g1")).with(add_data()));
        let r = e.cmd("Sync", &sync_req(vec![coll(&key, &cid, vec![t(a::GET_CHANGES, 0), add])])).await.xml();
        let c = first_coll(&r);
        let sid = c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
        let key = key_of(c);
        // Empty Birthday: status 6.
        let bad = Element::new(a::COMMANDS).with(
            Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(Element::new(a::APPLICATION_DATA).with(t(co::FILE_AS, "Ann")).with(Element::new(co::BIRTHDAY))),
        );
        let r = e.cmd("Sync", &sync_req(vec![coll(&key, &cid, vec![t(a::GET_CHANGES, 0), bad])])).await.xml();
        let c = first_coll(&r);
        assert_eq!(c.find(a::RESPONSES).unwrap().find(a::CHANGE).unwrap().text_of(a::STATUS), Some("6"));
        let key = key_of(c);
        let chg = Element::new(a::COMMANDS).with(
            Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(Element::new(a::APPLICATION_DATA).with(t(co::FILE_AS, "Ann")).with(t(co::LAST_NAME, "Moe"))),
        );
        e.cmd("Sync", &sync_req(vec![coll(&key, &cid, vec![t(a::GET_CHANGES, 0), chg])])).await.xml();
        let contacts = e.store.folder_by_role(e.bob, FolderRole::Contacts).await.unwrap();
        let items = e.store.items(e.bob, contacts.id).await.unwrap();
        let item = items.iter().rev().find(|i| i.props.to_string().contains("Moe")).expect("changed contact");
        let text = item.props.to_string();
        assert_eq!(text.contains("Contoso"), supported.is_some(), "company: {text}");
        assert!(!text.contains("555-0100"), "phone: {text}");
        let _ = item;
    }
    // A calendar key 0 with a Supported list that misses required tags is a protocol error.
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &ids["Calendar"], vec![Element::new(a::SUPPORTED).with(Element::new(cal::SUBJECT))])])).await.xml();
    assert_eq!(r.text_of(a::STATUS), Some("4"));
}

// ---------------------------------------------------------------------- meetings, exceptions, tasks and notes (lab-matched rules)

/// Sync (given version) of one collection of bob: Add `ad`, answer returned.
async fn add_item(e: &Env, ver: &str, cid: &str, ad: Element) -> (String, Element) {
    let r = e.cmd_v(ver, "Sync", &sync_req(vec![coll(0, cid, vec![])])).await.xml();
    let key = key_of(first_coll(&r));
    let add = Element::new(a::COMMANDS).with(Element::new(a::ADD).with(t(a::CLIENT_ID, "n1")).with(ad));
    let r = e.cmd_v(ver, "Sync", &sync_req(vec![coll(&key, cid, vec![t(a::GET_CHANGES, 0), add])])).await.xml();
    let c = first_coll(&r).clone();
    (key_of(&c), c)
}

/// Item as the client sees it after a fresh sync (all Adds of the collection).
async fn read_all(e: &Env, ver: &str, cid: &str) -> Vec<Element> {
    let r = e.cmd_v(ver, "Sync", &sync_req(vec![coll(0, cid, vec![])])).await.xml();
    let key = key_of(first_coll(&r));
    let r = e.cmd_v(ver, "Sync", &sync_req(vec![coll(&key, cid, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    let c = first_coll(&r);
    c.find(a::COMMANDS).map(|cm| cm.find_all(a::ADD).filter_map(|x| x.find(a::APPLICATION_DATA).cloned()).collect()).unwrap_or_default()
}

fn meeting_data(subject: &str) -> Element {
    Element::new(a::APPLICATION_DATA)
        .with(t(cal::TIME_ZONE, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="))
        .with(t(cal::START_TIME, "20261215T150000Z"))
        .with(t(cal::END_TIME, "20261215T160000Z"))
        .with(t(cal::SUBJECT, subject))
        .with(t(cal::ALL_DAY_EVENT, 0))
        .with(t(cal::BUSY_STATUS, 2))
        .with(t(cal::SENSITIVITY, 0))
        .with(t(cal::MEETING_STATUS, 1))
        .with(Element::new(cal::ATTENDEES).with(
            Element::new(cal::ATTENDEE).with(t(cal::EMAIL, "alice@example.com")).with(t(cal::NAME, "Alice")).with(t(cal::ATTENDEE_TYPE, 1)),
        ))
}

/// Exchange (lab): an appointment with attendees added at 16.x is sent (request to the attendees, copy in Sent Items);
/// up to 14.1 it is saved as a draft meeting and nothing goes out.
#[tokio::test]
async fn organizer_add_with_attendees_sends_requests_from_16() {
    for (ver, sent) in [("14.1", 0), ("16.1", 1)] {
        let e = env().await;
        let cal_id = folder_ids(&e).await["Calendar"].clone();
        let (_, c) = add_item(&e, ver, &cal_id, meeting_data("Plan")).await;
        assert_eq!(c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::STATUS), Some("1"), "{ver}");
        let inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
        let requests = e.store.items(e.alice, inbox.id).await.unwrap().iter().filter(|i| i.item_class == "IPM.Schedule.Meeting.Request").count();
        assert_eq!(requests, sent, "{ver}: requests in the attendee's inbox");
        let sent_items = e.store.folder_by_role(e.bob, FolderRole::SentItems).await.unwrap();
        let copies = e.store.items(e.bob, sent_items.id).await.unwrap().iter().filter(|i| i.item_class == "IPM.Schedule.Meeting.Request").count();
        assert_eq!(copies, sent, "{ver}: copies in Sent Items");
        // The attendee has not answered: the status the organizer reads is 0 (lab 16.1).
        let items = read_all(&e, ver, &cal_id).await;
        let st = items[0].find(cal::ATTENDEES).unwrap().find(cal::ATTENDEE).unwrap().text_of(cal::ATTENDEE_STATUS).map(str::to_owned);
        assert_eq!(st.as_deref(), Some("0"), "{ver}");
    }
}

/// Exchange (lab 14.1): a modified exception has no Deleted element and the properties in the order of the exception
/// sub-schema; missing Categories and OnlineMeeting links are empty elements.
#[tokio::test]
async fn exception_element_layout_at_14_1() {
    let e = env().await;
    let cal_id = folder_ids(&e).await["Calendar"].clone();
    let ad = Element::new(a::APPLICATION_DATA)
        .with(t(cal::START_TIME, "20261215T150000Z"))
        .with(t(cal::END_TIME, "20261215T160000Z"))
        .with(t(cal::SUBJECT, "Series"))
        .with(t(cal::ALL_DAY_EVENT, 0))
        .with(t(cal::BUSY_STATUS, 2))
        .with(t(cal::SENSITIVITY, 0))
        .with(Element::new(cal::RECURRENCE).with(t(cal::TYPE, 0)).with(t(cal::INTERVAL, 1)).with(t(cal::OCCURRENCES, 4)))
        .with(
            Element::new(cal::EXCEPTIONS)
                .with(Element::new(cal::EXCEPTION).with(t(cal::DELETED, 1)).with(t(cal::EXCEPTION_START_TIME, "20261216T150000Z")))
                .with(
                    Element::new(cal::EXCEPTION)
                        .with(t(cal::DELETED, 0))
                        .with(t(cal::EXCEPTION_START_TIME, "20261217T150000Z"))
                        .with(t(cal::SUBJECT, "Moved"))
                        .with(t(cal::START_TIME, "20261217T170000Z"))
                        .with(t(cal::END_TIME, "20261217T180000Z"))
                        .with(t(cal::LOCATION, "Elsewhere"))
                        .with(t(cal::BUSY_STATUS, 1))
                        .with(t(cal::REMINDER, 30)),
                ),
        );
    let (_, c) = add_item(&e, "14.1", &cal_id, ad).await;
    assert_eq!(c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::STATUS), Some("1"));
    let items = read_all(&e, "14.1", &cal_id).await;
    let exceptions = items[0].find(cal::EXCEPTIONS).unwrap();
    let list: Vec<&Element> = exceptions.find_all(cal::EXCEPTION).collect();
    assert_eq!(list.len(), 2);
    let tags = |x: &Element| x.children.iter().map(|c| c.tag).collect::<Vec<_>>();
    assert_eq!(tags(list[0]), vec![cal::DELETED, cal::EXCEPTION_START_TIME]);
    assert_eq!(
        tags(list[1]),
        vec![
            cal::START_TIME,
            cal::SUBJECT,
            cal::LOCATION,
            cal::END_TIME,
            cal::CATEGORIES,
            cal::EXCEPTION_START_TIME,
            cal::BUSY_STATUS,
            cal::REMINDER,
            cal::ONLINE_MEETING_CONF_LINK,
            cal::ONLINE_MEETING_EXTERNAL_LINK,
        ]
    );
}

/// The Notes `LastModifiedDate` is StoreObjectSchema.LastModifiedTime (the stored modification time unless the note
/// carries one): a read flip leaves it, a change of the note moves it.
#[tokio::test]
async fn note_last_modified_date_is_the_stored_modification_time() {
    use ex_wbxml::tags::notes;
    let e = env().await;
    let ids = folder_ids(&e).await;
    let nid = ids["Notes"].clone();
    let ad = Element::new(a::APPLICATION_DATA).with(t(notes::SUBJECT, "Memo")).with(t(notes::MESSAGE_CLASS, "IPM.StickyNote"));
    add_item(&e, "14.1", &nid, ad).await;
    let folder = e.store.folder_by_role(e.bob, FolderRole::Notes).await.unwrap();
    let item = e.store.items(e.bob, folder.id).await.unwrap().remove(0);
    e.store.set_item_times(e.bob, item.id, Some(1_600_000_000_000), Some(1_600_000_000_000)).await.unwrap();
    let shown = || async { read_all(&e, "14.1", &nid).await[0].text_of(notes::LAST_MODIFIED_DATE).map(str::to_owned) };
    assert_eq!(shown().await.as_deref(), Some("20200913T122640Z"), "the stored modification time, not the delivery time");
    e.store.set_flags(e.bob, item.id, Flags::SEEN, None).await.unwrap();
    assert_eq!(shown().await.as_deref(), Some("20200913T122640Z"), "a read flip is not a modification");
    let mut props = item.props.clone();
    props["Subject"] = serde_json::json!("Memo 2");
    e.store.update_props(e.bob, item.id, "Memo 2", &props).await.unwrap();
    let now = shown().await.unwrap();
    assert!(now.as_str() > "20200913T122640Z" && now.as_str() > "20250101T000000Z", "a change moves it: {now}");
}

/// Exchange (lab): an empty number in a task Change is item status 6; completing a task turns its reminder off; a Notes
/// Change without MessageClass is status 6.
#[tokio::test]
async fn task_and_note_change_rules() {
    use ex_wbxml::tags::{notes, tasks};
    let e = env().await;
    let ids = folder_ids(&e).await;
    let (tid, nid) = (ids["Tasks"].clone(), ids["Notes"].clone());
    let ad = Element::new(a::APPLICATION_DATA)
        .with(t(tasks::SUBJECT, "Pay"))
        .with(t(tasks::IMPORTANCE, 1))
        .with(t(tasks::REMINDER_SET, 1))
        .with(t(tasks::REMINDER_TIME, "2026-12-15T06:00:00.000Z"));
    let (key, c) = add_item(&e, "14.1", &tid, ad).await;
    let sid = c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
    let change = |data: Element| Element::new(a::COMMANDS).with(Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(data));
    let r = e
        .cmd("Sync", &sync_req(vec![coll(&key, &tid, vec![t(a::GET_CHANGES, 0), change(Element::new(a::APPLICATION_DATA).with(t(tasks::SUBJECT, "Pay")).with(Element::new(tasks::IMPORTANCE)))])]))
        .await
        .xml();
    let c = first_coll(&r);
    assert_eq!(c.find(a::RESPONSES).unwrap().find(a::CHANGE).unwrap().text_of(a::STATUS), Some("6"));
    let key = key_of(c);
    let done = Element::new(a::APPLICATION_DATA)
        .with(t(tasks::SUBJECT, "Pay"))
        .with(t(tasks::COMPLETE, 1))
        .with(t(tasks::DATE_COMPLETED, "2026-12-05T12:00:00.000Z"));
    e.cmd("Sync", &sync_req(vec![coll(&key, &tid, vec![t(a::GET_CHANGES, 0), change(done)])])).await.xml();
    let items = read_all(&e, "14.1", &tid).await;
    assert_eq!(items[0].text_of(tasks::COMPLETE), Some("1"));
    assert_eq!(items[0].text_of(tasks::REMINDER_SET), Some("0"));

    // A note: Change without MessageClass.
    let ad = Element::new(a::APPLICATION_DATA).with(t(notes::SUBJECT, "Memo")).with(t(notes::MESSAGE_CLASS, "IPM.StickyNote"));
    let (key, c) = add_item(&e, "14.1", &nid, ad).await;
    let sid = c.find(a::RESPONSES).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
    let ch = Element::new(a::COMMANDS).with(Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(Element::new(a::APPLICATION_DATA).with(t(notes::SUBJECT, "Memo 2"))));
    let r = e.cmd("Sync", &sync_req(vec![coll(&key, &nid, vec![t(a::GET_CHANGES, 0), ch])])).await.xml();
    assert_eq!(first_coll(&r).find(a::RESPONSES).unwrap().find(a::CHANGE).unwrap().text_of(a::STATUS), Some("6"));
}

/// A calendar like one migrated from Exchange 2016 (JSON props, no blob, odd items among the others): Sync lists every item and
/// one without a start or a subject does not stop the others.
#[tokio::test]
async fn sync_lists_migrated_calendar_items_whatever_their_shape() {
    use ex_store::NewItem;
    use serde_json::json;
    let e = env().await;
    let cal_id = folder_ids(&e).await["Calendar"].clone();
    let calendar = e.store.folder_by_role(e.bob, FolderRole::Calendar).await.unwrap();
    let base = |subject: Option<&str>, start: Option<&str>, end: Option<&str>| {
        let mut v = json!({"all_day": false, "busy": "busy", "dtstamp": "2026-01-01T00:00:00Z", "global_object_id": "BAAAAIIA4AB0xbcQGoLgCAAAAAA=",
            "is_cancelled": false, "is_meeting": false, "is_received": false, "meeting_request_sent": false, "response_requested": false,
            "sensitivity": "normal", "sequence": 0, "uid": "u", "start": start, "end": end, "organizer": {"name": "Bob", "email": "bob@example.com"},
            "my_response": "organizer", "timezone": "Pacific Standard Time", "reminder_minutes": null});
        if let Some(s) = subject {
            v["subject"] = json!(s);
        }
        v
    };
    let mut items = vec![
        base(Some("plain"), Some("2026-12-08T18:00:00Z"), Some("2026-12-08T19:00:00Z")),
        base(None, Some("2026-12-08T20:00:00Z"), Some("2026-12-08T21:00:00Z")),
        base(Some("nullstart"), None, None),
        base(Some("allday"), Some("2026-12-09T08:00:00Z"), Some("2026-12-10T08:00:00Z")),
        base(Some("yearly31"), Some("2002-12-31T08:00:00Z"), Some("2003-01-01T08:00:00Z")),
        base(Some("weekly"), Some("2025-01-06T18:00:00Z"), Some("2025-01-06T19:00:00Z")),
    ];
    items[3]["all_day"] = json!(true);
    items[3].as_object_mut().unwrap().remove("timezone");
    items[4]["all_day"] = json!(true);
    items[4].as_object_mut().unwrap().remove("timezone");
    items[4]["recurrence"] = json!({"interval": 1, "pattern": {"day": 31, "month": 12, "type": "yearly_by_date"}, "range": {"date": "2024-12-31T00:00:00Z", "type": "until"}});
    items[5]["recurrence"] = json!({"interval": 1, "pattern": {"days": ["monday"], "type": "weekly"}, "range": {"type": "no_end"}});
    items[5]["deleted_occurrences"] = json!(["2026-12-14T18:00:00Z"]);
    items[5]["exceptions"] = json!([{"original_start": "2026-12-21T18:00:00Z", "start": "2026-12-21T20:00:00Z", "end": "2026-12-21T21:00:00Z", "subject": "moved"}]);
    items[0]["attendees"] = json!([{"name": "Al", "email": "al@example.com", "kind": "required", "response": "accepted"}]);
    items[0]["attachments"] = json!([{"name": "a.txt", "content_type": "text/plain", "inline": false, "size": 2, "data": "aGk="}]);
    items[0]["categories"] = json!(["Blue"]);
    items[0]["body"] = json!({"kind": "html", "text": "<p>hi</p>"});
    for p in items {
        let subject = p["subject"].as_str().unwrap_or("").to_owned();
        e.store.create_item(e.bob, calendar.id, NewItem { item_class: "IPM.Appointment".into(), subject, props: p, flags: Flags::SEEN, keywords: vec![] }).await.unwrap();
    }
    e.store.create_item(e.bob, calendar.id, NewItem { item_class: "IPM.Note".into(), subject: "stray".into(), props: json!({}), flags: Flags::SEEN, keywords: vec![] }).await.unwrap();
    let (_, c) = prime(&e, &cal_id, vec![]).await;
    let adds: Vec<&Element> = c.find(a::COMMANDS).map(|c| c.children.iter().filter(|x| x.tag == a::ADD).collect()).unwrap_or_default();
    let subjects: Vec<String> = adds.iter().map(|x| x.find(a::APPLICATION_DATA).and_then(|d| d.text_of(cal::SUBJECT)).unwrap_or("").to_owned()).collect();
    for s in ["plain", "allday", "yearly31", "weekly", "nullstart"] {
        assert!(subjects.iter().any(|x| x == s), "{s} missing: {subjects:?}");
    }
    assert!(subjects.iter().any(|x| x.is_empty()), "the item without a subject is listed: {subjects:?}");
}

// Command.ExecuteCommand adds X-MS-RP/MS-ASProtocolVersions/MS-ASProtocolCommands to the completed answer of any
// command, also an empty one (lab: SendMail from a device that never synchronised).
#[tokio::test]
async fn first_command_of_a_new_device_carries_the_upgrade_headers_even_when_empty() {
    let e = env().await;
    let mime = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: hdr\r\n\r\nx\r\n";
    let r = e.send(Env::post_req("bob@example.com", "SendMail", "14.1", "FRESHDEV", Some(&send_mail("h1", mime, false)))).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.is_empty());
    for h in ["x-ms-rp", "ms-asprotocolversions", "ms-asprotocolcommands"] {
        assert!(r.headers.contains_key(h), "{h} missing on the first answer of a new device");
    }
    let r = e.send(Env::post_req("bob@example.com", "SendMail", "14.1", "FRESHDEV", Some(&send_mail("h2", mime, false)))).await;
    assert!(r.body.is_empty());
    assert!(!r.headers.contains_key("x-ms-rp"), "the second answer of the device has no upgrade headers");
}

#[tokio::test]
async fn sync_integer_and_flag_elements_that_do_not_parse_are_protocol_errors() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox = ids["Inbox"].clone();
    let status = |r: Element| r.text_of(a::STATUS).map(str::to_owned);
    for (label, tag, val) in [("wait -1", a::WAIT, "-1"), ("hbi huge", a::HEARTBEAT_INTERVAL, "99999999999"), ("window -1", a::WINDOW_SIZE, "-1")] {
        let mut req = sync_req(vec![coll(0, &inbox, vec![])]);
        req.push(t(tag, val));
        assert_eq!(status(e.cmd("Sync", &req).await.xml()).as_deref(), Some("4"), "{label}");
    }
    for (label, tag, val) in [("getchanges abc", a::GET_CHANGES, "abc"), ("deletesasmoves abc", a::DELETES_AS_MOVES, "abc"), ("getchanges 2", a::GET_CHANGES, "2"),
                              ("getchanges blank", a::GET_CHANGES, " 1")] {
        let req = sync_req(vec![coll(0, &inbox, vec![t(tag, val)])]);
        assert_eq!(status(e.cmd("Sync", &req).await.xml()).as_deref(), Some("4"), "{label}");
    }
    // The valid forms still work, and 12.0 ignores the two flags.
    let req = sync_req(vec![coll(0, &inbox, vec![t(a::DELETES_AS_MOVES, 0), t(a::GET_CHANGES, 1)])]);
    assert_eq!(first_coll(&e.cmd("Sync", &req).await.xml()).text_of(a::STATUS), Some("1"));
}

// All checked on the lab.
#[tokio::test]
async fn folder_commands_accept_the_previous_key_and_refuse_default_folders_and_bad_types() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let key = e.cmd("FolderSync", &foldersync("0")).await.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let create = |k: &str, name: &str, ty: i64| {
        Element::new(fh::FOLDER_CREATE).with(t(fh::SYNC_KEY, k)).with(t(fh::PARENT_ID, "0")).with(t(fh::DISPLAY_NAME, name)).with(t(fh::TYPE, ty))
    };
    let r = e.cmd("FolderCreate", &create(&key, "One", 12)).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    let sid = r.text_of(fh::SERVER_ID).unwrap().to_owned();
    let key2 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    // The key before the last change still works: processed again, the answer carries previous + 1.
    let r = e.cmd("FolderCreate", &create(&key, "Two", 1)).await.xml();
    assert_eq!(r.text_of(fh::STATUS), Some("1"));
    assert_eq!(r.text_of(fh::SYNC_KEY), Some(key2.as_str()));
    // A key that is neither is 9; types: 1 and 12..17 work, the default folder types are 10, 19 is 3 from 14.0 on.
    assert_eq!(e.cmd("FolderCreate", &create("12345", "X", 12)).await.xml().text_of(fh::STATUS), Some("9"));
    let mut k = key2.clone();
    for (ty, want) in [(13, "1"), (5, "10"), (8, "10"), (99, "10"), (19, "3")] {
        let r = e.cmd("FolderCreate", &create(&k, &format!("T{ty}"), ty)).await.xml();
        assert_eq!(r.text_of(fh::STATUS), Some(want), "type {ty}");
        if want == "1" {
            k = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
        }
    }
    // A default folder is never renamed or moved: 2.
    let upd = |k: &str, id: &str, name: &str| Element::new(fh::FOLDER_UPDATE).with(t(fh::SYNC_KEY, k)).with(t(fh::SERVER_ID, id)).with(t(fh::PARENT_ID, "0")).with(t(fh::DISPLAY_NAME, name));
    assert_eq!(e.cmd("FolderUpdate", &upd(&k, &ids["Inbox"], "Inbox2")).await.xml().text_of(fh::STATUS), Some("2"));
    // The folder "Two"/"T13" was made after `key2`: with the previous key the device state does not know it yet.
    let r = e.cmd("FolderCreate", &create(&k, "Three", 12)).await.xml();
    let k3 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let sid3 = r.text_of(fh::SERVER_ID).unwrap().to_owned();
    assert_eq!(e.cmd("FolderUpdate", &upd(&k, &sid3, "Three2")).await.xml().text_of(fh::STATUS), Some("110"));
    // With the current key it is renamed; an older folder is fine with the previous key.
    assert_eq!(e.cmd("FolderUpdate", &upd(&k3, &sid3, "Three2")).await.xml().text_of(fh::STATUS), Some("1"));
    assert_ne!(sid, sid3);
}

/// Exchange validates the folder commands against their versioned request XSD before running them
/// (`Validator.ValidateXml`): the children are a fixed sequence, `DisplayName` is 1..=256 characters and ids are at
/// most 64; a violation is the command's validation error, `FolderHierarchy/Status 10`. A rename or move onto a
/// sibling's name is 2 (`Folder.Save` FolderNameConflict / `MailboxSession.Move` ObjectExistedException).
// FolderUpdateCommand.ProcessFolderNameChange
#[tokio::test]
async fn folder_commands_validate_the_request_schema_and_name_conflicts() {
    let e = env().await;
    let key = e.cmd("FolderSync", &foldersync("0")).await.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let create = |k: &str, parent: &str, name: &str, ty: i64| {
        Element::new(fh::FOLDER_CREATE).with(t(fh::SYNC_KEY, k)).with(t(fh::PARENT_ID, parent)).with(t(fh::DISPLAY_NAME, name)).with(t(fh::TYPE, ty))
    };
    let status = |r: Element| r.text_of(fh::STATUS).map(str::to_owned);
    // A 300-character display name and a child out of schema order (or an extra child) are Status 10.
    assert_eq!(status(e.cmd("FolderCreate", &create(&key, "0", &"n".repeat(300), 12)).await.xml()).as_deref(), Some("10"));
    let swapped = Element::new(fh::FOLDER_CREATE).with(t(fh::PARENT_ID, "0")).with(t(fh::SYNC_KEY, &key)).with(t(fh::DISPLAY_NAME, "S")).with(t(fh::TYPE, 12));
    assert_eq!(status(e.cmd("FolderCreate", &swapped).await.xml()).as_deref(), Some("10"));
    let extra = Element::new(fh::FOLDER_CREATE).with(t(fh::SYNC_KEY, &key)).with(t(fh::PARENT_ID, "0")).with(t(fh::DISPLAY_NAME, "S")).with(t(fh::TYPE, 12)).with(t(fh::DISPLAY_NAME, "S2"));
    assert_eq!(status(e.cmd("FolderCreate", &extra).await.xml()).as_deref(), Some("10"));
    // Two real folders for the name-conflict checks.
    let r = e.cmd("FolderCreate", &create(&key, "0", "One", 12)).await.xml();
    let (sid_one, mut k) = (r.text_of(fh::SERVER_ID).unwrap().to_owned(), r.text_of(fh::SYNC_KEY).unwrap().to_owned());
    let r = e.cmd("FolderCreate", &create(&k, "0", "Two", 12)).await.xml();
    let (sid_two, k2) = (r.text_of(fh::SERVER_ID).unwrap().to_owned(), r.text_of(fh::SYNC_KEY).unwrap().to_owned());
    // A FolderSync never sends the client's own folder operations back, including the replay with the previous key
    // (the client lost the last answer).
    let adds = |r: Element| -> Vec<String> {
        r.find(fh::CHANGES).map(|c| c.find_all(fh::ADD).filter_map(|a| a.text_of(fh::DISPLAY_NAME).map(str::to_owned)).collect()).unwrap_or_default()
    };
    let cur = e.cmd("FolderSync", &foldersync(&k2)).await.xml();
    assert!(!adds(cur).contains(&"Two".to_owned()), "current key re-sent the client's create");
    // The first answer made k2 the previous key; presenting it again is the recovery replay.
    let rec = e.cmd("FolderSync", &foldersync(&k2)).await.xml();
    assert!(!adds(rec.clone()).contains(&"Two".to_owned()), "recovery key re-sent the client's create");
    k = rec.text_of(fh::SYNC_KEY).unwrap().to_owned();
    let upd = |k: &str, id: &str, parent: &str, name: &str| {
        Element::new(fh::FOLDER_UPDATE).with(t(fh::SYNC_KEY, k)).with(t(fh::SERVER_ID, id)).with(t(fh::PARENT_ID, parent)).with(t(fh::DISPLAY_NAME, name))
    };
    // ParentId is required by the update schema.
    let no_parent =
        Element::new(fh::FOLDER_UPDATE).with(t(fh::SYNC_KEY, &k)).with(t(fh::SERVER_ID, &sid_two)).with(t(fh::DISPLAY_NAME, "Two2"));
    assert_eq!(status(e.cmd("FolderUpdate", &no_parent).await.xml()).as_deref(), Some("10"));
    // A sibling's name (One) and a default folder's name (Calendar) are conflicts; the rename itself succeeds.
    assert_eq!(status(e.cmd("FolderUpdate", &upd(&k, &sid_two, "0", "One")).await.xml()).as_deref(), Some("2"));
    assert_eq!(status(e.cmd("FolderUpdate", &upd(&k, &sid_two, "0", "Calendar")).await.xml()).as_deref(), Some("2"));
    let r = e.cmd("FolderUpdate", &upd(&k, &sid_two, "0", "Two2")).await.xml();
    assert_eq!(status(r.clone()).as_deref(), Some("1"));
    k = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    assert_ne!(sid_one, sid_two);
    // Delete takes exactly SyncKey and ServerId.
    let del = Element::new(fh::FOLDER_DELETE).with(t(fh::SYNC_KEY, &k)).with(t(fh::SERVER_ID, &sid_two)).with(t(fh::DISPLAY_NAME, "x"));
    assert_eq!(status(e.cmd("FolderDelete", &del).await.xml()).as_deref(), Some("10"));
    let del = Element::new(fh::FOLDER_DELETE).with(t(fh::SYNC_KEY, &k)).with(t(fh::SERVER_ID, &sid_two));
    assert_eq!(status(e.cmd("FolderDelete", &del).await.xml()).as_deref(), Some("1"));
}

/// A `{GUID}n` folder SyncKey disables recovery: the previous key in that form is InvalidSyncKey (9) while the plain
/// previous key is the recovery replay; the current key works in either form.
#[tokio::test]
async fn a_braced_folder_sync_key_does_not_allow_recovery() {
    let e = env().await;
    let k0 = e.cmd("FolderSync", &foldersync("0")).await.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let create = |k: &str, name: &str| {
        Element::new(fh::FOLDER_CREATE).with(t(fh::SYNC_KEY, k)).with(t(fh::PARENT_ID, "0")).with(t(fh::DISPLAY_NAME, name)).with(t(fh::TYPE, 12))
    };
    let k1 = e.cmd("FolderCreate", &create(&k0, "Rec1")).await.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let k2 = e.cmd("FolderCreate", &create(&k1, "Rec2")).await.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let braced = |k: &str| format!("{{6F9619FF-8B86-D011-B42D-00C04FC964FF}}{k}");
    // Previous key, braced: no recovery, for FolderSync and for the modifying commands.
    assert_eq!(e.cmd("FolderSync", &foldersync(&braced(&k1))).await.xml().text_of(fh::STATUS), Some("9"));
    assert_eq!(e.cmd("FolderCreate", &create(&braced(&k1), "Rec3")).await.xml().text_of(fh::STATUS), Some("9"));
    // A `}` first or last is not the braced form: the whole text must be a number (9).
    assert_eq!(e.cmd("FolderSync", &foldersync(&format!("}}{k2}"))).await.xml().text_of(fh::STATUS), Some("9"));
    assert_eq!(e.cmd("FolderSync", &foldersync(&format!("{k2}}}"))).await.xml().text_of(fh::STATUS), Some("9"));
    // Plain previous key recovers; the current key works braced.
    assert_eq!(e.cmd("FolderCreate", &create(&k1, "Rec3")).await.xml().text_of(fh::STATUS), Some("1"));
}

/// A `{GUID}n` Sync / GetItemEstimate SyncKey is read after the last `}` and disables recovery: the previous key in that form is
/// InvalidSyncKey (3 / 4) while the plain previous key is the recovery replay; the current key works braced.
#[tokio::test]
async fn a_braced_sync_key_does_not_allow_recovery() {
    let e = env().await;
    let inbox_id = folder_ids(&e).await["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let (k1, _) = prime(&e, &inbox_id, vec![]).await;
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let r = e.cmd("Sync", &sync_req(vec![coll(&k1, &inbox_id, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    let k2 = key_of(first_coll(&r));
    assert_ne!(k1, k2);
    let braced = |k: &str| format!("{{6F9619FF-8B86-D011-B42D-00C04FC964FF}}{k}");
    let est = |k: &str| {
        Element::new(ge::GET_ITEM_ESTIMATE)
            .with(Element::new(ge::COLLECTIONS).with(Element::new(ge::COLLECTION).with(t(a::SYNC_KEY, k)).with(t(ge::COLLECTION_ID, &inbox_id))))
    };
    let est_status = |r: Element| r.find(ge::RESPONSE).and_then(|x| x.text_of(ge::STATUS)).map(str::to_owned);
    // GetItemEstimate: braced previous key is 4, braced current key and plain previous key are 1.
    assert_eq!(est_status(e.cmd("GetItemEstimate", &est(&braced(&k1))).await.xml()).as_deref(), Some("4"));
    assert_eq!(est_status(e.cmd("GetItemEstimate", &est(&braced(&k2))).await.xml()).as_deref(), Some("1"));
    assert_eq!(est_status(e.cmd("GetItemEstimate", &est(&k1)).await.xml()).as_deref(), Some("1"));
    // Sync: the braced previous key is InvalidSyncKey (3), the plain one replays the batch.
    let r = e.cmd("Sync", &sync_req(vec![coll(braced(&k1), &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("3"));
    let r = e.cmd("Sync", &sync_req(vec![coll(&k1, &inbox_id, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("1"));
    assert!(first_coll(&r).find(a::COMMANDS).unwrap().find(a::ADD).is_some(), "the plain previous key replays the change");
    // A `}` last is not the braced form: the whole text must be a number.
    let r = e.cmd("Sync", &sync_req(vec![coll(format!("{k2}}}"), &inbox_id, vec![t(a::GET_CHANGES, 1)])])).await.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("3"));
}

/// The Sync Issues tree Outlook creates and registers is listed by FolderSync (a generic mail folder, Type 12) like any other
/// folder that is not hidden; the other internal folders are not.
#[tokio::test]
async fn folder_sync_lists_the_registered_sync_issues_folders() {
    let e = env().await;
    let k0 = e.cmd("FolderSync", &foldersync("0")).await.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let top = e.store.folder_by_role(e.bob, FolderRole::MsgFolderRoot).await.unwrap();
    let sync = e.store.create_folder(e.bob, top.id, "Sync Issues", "IPF.Note").await.unwrap();
    let conflicts = e.store.create_folder(e.bob, sync.id, "Conflicts", "IPF.Note").await.unwrap();
    assert!(e.store.register_sync_issue_folders(e.bob, &[("syncissues", sync.id), ("conflicts", conflicts.id)]).await.unwrap());
    let r = e.cmd("FolderSync", &foldersync(&k0)).await.xml();
    let adds: Vec<&Element> = r.find(fh::CHANGES).unwrap().find_all(fh::ADD).collect();
    let find = |n: &str| adds.iter().find(|f| f.text_of(fh::DISPLAY_NAME) == Some(n)).copied();
    let s = find("Sync Issues").expect("Sync Issues is listed");
    assert_eq!(s.text_of(fh::PARENT_ID), Some("0"));
    assert_eq!(s.text_of(fh::TYPE), Some("12"));
    let c = find("Conflicts").expect("Conflicts is listed");
    assert_eq!(c.text_of(fh::PARENT_ID), s.text_of(fh::SERVER_ID));
    for internal in ["Common Views", "Finder", "Schedule", "Shortcuts"] {
        assert!(find(internal).is_none(), "{internal} stays internal");
    }
    // Its items can be synchronised like those of any mail folder.
    let cid = c.text_of(fh::SERVER_ID).unwrap().to_owned();
    let r = e.cmd("Sync", &sync_req(vec![coll(0, &cid, vec![])])).await.xml();
    assert_eq!(first_coll(&r).text_of(a::STATUS), Some("1"));
}

/// A Sync Issues folder that was listed and is deleted later (Outlook deletes what it registered) is sent as a Delete:
/// the store's ordinary folder changes leave internal folders out, deleted or not.
#[tokio::test]
async fn folder_sync_deletes_a_removed_sync_issues_folder() {
    use sqlx::Connection;
    let e = env().await;
    let top = e.store.folder_by_role(e.bob, FolderRole::MsgFolderRoot).await.unwrap();
    let sync = e.store.create_folder(e.bob, top.id, "Sync Issues", "IPF.Note").await.unwrap();
    assert!(e.store.register_sync_issue_folders(e.bob, &[("syncissues", sync.id)]).await.unwrap());
    let k0 = e.cmd("FolderSync", &foldersync("0")).await.xml().text_of(fh::SYNC_KEY).unwrap().to_owned();
    let r = e.cmd("FolderSync", &foldersync(&k0)).await.xml();
    let k1 = r.text_of(fh::SYNC_KEY).unwrap().to_owned();
    // Outlook deleted it.
    let modseq = e.store.modseq(e.bob).await.unwrap() + 1;
    let mut c = sqlx::SqliteConnection::connect(&format!("sqlite://{}", e._dir.path().join("store.db").display())).await.unwrap();
    sqlx::query("UPDATE folder SET deleted = 1, modseq = ? WHERE id = ?").bind(modseq).bind(sync.id).execute(&mut c).await.unwrap();
    let r = e.cmd("FolderSync", &foldersync(&k1)).await.xml();
    assert!(r.find(fh::CHANGES).and_then(|c| c.find(fh::DELETE)).is_some(), "a Delete for the Sync Issues folder");
}

// Lab (Exchange SE 15.2.2562): a base64 request line must decode completely; an unknown command, an empty device id,
// an unknown parameter tag, a truncated record, garbage, or an MS-ASProtocolVersion header next to the binary form
// are a bare 400. The User parameter is tag 8, Options (SaveInSent in bit 0) tag 7.
#[tokio::test]
async fn base64_query_form_is_strict() {
    let e = env().await;
    let line = |ver: u8, cmd: u8, dev: &[u8], tail: &[u8]| {
        let mut q = vec![ver, cmd, 0x09, 0x04, dev.len() as u8];
        q.extend_from_slice(dev);
        q.push(0);
        q.push(6);
        q.extend_from_slice(b"iPhone");
        q.extend_from_slice(tail);
        base64::engine::general_purpose::STANDARD.encode(q)
    };
    let send = |enc: String, version: Option<&str>| {
        let mut b = Request::builder()
            .method("POST")
            .uri(format!("/Microsoft-Server-ActiveSync?{enc}"))
            .header(header::AUTHORIZATION, basic("bob@example.com"))
            .header(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml");
        if let Some(v) = version {
            b = b.header("MS-ASProtocolVersion", v);
        }
        e.send(b.body(Body::from(encode(&foldersync("0")))).unwrap())
    };
    let user = [&[8u8, 15][..], b"bob@example.com"].concat();
    assert_eq!(send(line(141, 9, b"DEV9", &user), None).await.status, StatusCode::OK);
    assert_eq!(send(line(141, 99, b"DEV9", &[]), None).await.status, StatusCode::BAD_REQUEST, "unknown command");
    assert_eq!(send(line(141, 9, b"", &[]), None).await.status, StatusCode::BAD_REQUEST, "empty device id");
    assert_eq!(send(line(141, 9, b"DEV9", &[9, 1, 1]), None).await.status, StatusCode::BAD_REQUEST, "unknown tag");
    assert_eq!(send(line(141, 9, b"DEV9", &[1, 9, b'5']), None).await.status, StatusCode::BAD_REQUEST, "truncated record");
    assert_eq!(send("AAAAAAAAAAAAAAAA".to_owned(), None).await.status, StatusCode::BAD_REQUEST, "garbage");
    assert_eq!(send(line(141, 9, b"DEV9", &[]), Some("14.1")).await.status, StatusCode::BAD_REQUEST, "version header");
}

// Lab: the handler reads one document and ignores whatever follows it in the request body (trailing zeros, a
// padded body); a truncated document is still FolderSync/Status 102.
#[tokio::test]
async fn bytes_after_the_request_document_are_ignored() {
    let e = env().await;
    let good = encode(&foldersync("0"));
    for tail in [&b"\0"[..], b"abc", &[0u8; 4096][..]] {
        let mut raw = good.clone();
        raw.extend_from_slice(tail);
        let mut req = Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV1", None);
        req.headers_mut().insert(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml".parse().unwrap());
        *req.body_mut() = Body::from(raw);
        assert_eq!(e.send(req).await.xml().text_of(fh::STATUS), Some("1"));
    }
    let mut req = Env::post_req("bob@example.com", "FolderSync", "14.1", "DEV1", None);
    req.headers_mut().insert(header::CONTENT_TYPE, "application/vnd.ms-sync.wbxml".parse().unwrap());
    *req.body_mut() = Body::from(good[..good.len() - 2].to_vec());
    assert_eq!(e.send(req).await.xml().text_of(fh::STATUS), Some("102"));
}

// ---------------------------------------------------------------------- SendMail / SmartReply / SmartForward validation
#[tokio::test]
async fn send_family_follows_the_request_schemas_and_source_rules() {
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    prime(&e, &inbox_id, vec![]).await;
    let mime = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: RE: x\r\nContent-Type: text/plain\r\n\r\nMy answer\r\n";
    let status = |r: Resp| r.xml().text_of(cm::STATUS).map(str::to_owned);
    let alice_inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap().id;
    let sent_to_alice = || async { e.store.items(e.alice, alice_inbox).await.unwrap().len() };

    // SendMail schema: ClientId 1..=40, once; no unknown elements.
    let m = || Element::opaque(cm::MIME, mime);
    let no_client = Element::new(cm::SEND_MAIL).with(m());
    assert_eq!(status(e.cmd("SendMail", &no_client).await).as_deref(), Some("103"));
    let long_client = Element::new(cm::SEND_MAIL).with(t(cm::CLIENT_ID, "x".repeat(41))).with(m());
    assert_eq!(status(e.cmd("SendMail", &long_client).await).as_deref(), Some("103"));
    let twice = Element::new(cm::SEND_MAIL).with(t(cm::CLIENT_ID, "a")).with(t(cm::CLIENT_ID, "b")).with(m());
    assert_eq!(status(e.cmd("SendMail", &twice).await).as_deref(), Some("103"));
    let unknown = Element::new(cm::SEND_MAIL).with(t(cm::CLIENT_ID, "a")).with(m()).with(Element::new(cm::REPLACE_MIME));
    assert_eq!(status(e.cmd("SendMail", &unknown).await).as_deref(), Some("103"));
    assert_eq!(sent_to_alice().await, 0);

    // Smart commands need a Source and a Mime (SmartForward needs no Mime).
    let src = |ch: Vec<Element>| Element::new(cm::SOURCE).with_all(ch);
    let reply = |source: Option<Element>| {
        let mut r = Element::new(cm::SMART_REPLY).with(t(cm::CLIENT_ID, "r")).with(m());
        if let Some(s) = source {
            r.push(s);
        }
        r
    };
    assert_eq!(status(e.cmd("SmartReply", &reply(None)).await).as_deref(), Some("103"));
    let no_mime = Element::new(cm::SMART_REPLY).with(t(cm::CLIENT_ID, "r")).with(src(vec![t(cm::ITEM_ID, format!("{inbox_id}:1"))]));
    assert_eq!(status(e.cmd("SmartReply", &no_mime).await).as_deref(), Some("103"));

    // ParseXmlRequest: no ItemId/LongId, or a LongId with a FolderId, is 105; a bad InstanceId 104.
    let id = format!("{inbox_id}:1");
    assert_eq!(status(e.cmd("SmartReply", &reply(Some(src(vec![t(cm::FOLDER_ID, &inbox_id)])))).await).as_deref(), Some("105"));
    assert_eq!(status(e.cmd("SmartReply", &reply(Some(src(vec![t(cm::LONG_ID, &id), t(cm::FOLDER_ID, &inbox_id)])))).await).as_deref(), Some("105"));
    assert_eq!(status(e.cmd("SmartReply", &reply(Some(src(vec![t(cm::ITEM_ID, &id), t(cm::FOLDER_ID, &inbox_id), t(cm::INSTANCE_ID, "yesterday")])))).await).as_deref(), Some("104"));
    // A folder the device never synced has no sync state (132); an unknown item is 150.
    assert_eq!(status(e.cmd("SmartReply", &reply(Some(src(vec![t(cm::ITEM_ID, "99:1"), t(cm::FOLDER_ID, "99")])))).await).as_deref(), Some("132"));
    assert_eq!(status(e.cmd("SmartReply", &reply(Some(src(vec![t(cm::ITEM_ID, format!("{inbox_id}:77")), t(cm::FOLDER_ID, &inbox_id)])))).await).as_deref(), Some("150"));
    // The client's message is judged before the source: no recipient beats an unknown item.
    let no_rcpt = Element::new(cm::SMART_REPLY)
        .with(t(cm::CLIENT_ID, "r"))
        .with(src(vec![t(cm::ITEM_ID, "9:9"), t(cm::FOLDER_ID, &inbox_id)]))
        .with(Element::opaque(cm::MIME, "From: bob@example.com\r\nSubject: x\r\n\r\ny\r\n"));
    assert_eq!(status(e.cmd("SmartReply", &no_rcpt).await).as_deref(), Some("119"));
    assert_eq!(sent_to_alice().await, 0);

    // No FolderId: the Inbox. A LongId names collection and item in one value.
    let r = e.cmd("SmartReply", &reply(Some(src(vec![t(cm::ITEM_ID, &id)])))).await;
    assert!(r.body.is_empty(), "{:?}", r.body);
    let long = Element::new(cm::SMART_REPLY).with(t(cm::CLIENT_ID, "r-long")).with(src(vec![t(cm::LONG_ID, &id)])).with(m());
    assert!(e.cmd("SmartReply", &long).await.body.is_empty());
    assert_eq!(sent_to_alice().await, 2);

    // 16.0 SmartForward: Mime excludes Importance/Body/Forwardees (178); without Mime SaveInSentItems is 178 and the
    // Forwardees are required (179).
    let fwd = |ch: Vec<Element>| Element::new(cm::SMART_FORWARD).with(t(cm::CLIENT_ID, "f")).with(src(vec![t(cm::ITEM_ID, &id), t(cm::FOLDER_ID, &inbox_id)])).with_all(ch);
    let e_ref = &e;
    let v16 = |req: Element| async move { status(e_ref.cmd_v("16.0", "SmartForward", &req).await) };
    assert_eq!(v16(fwd(vec![m(), t(cm::IMPORTANCE, 1)])).await.as_deref(), Some("178"));
    let one_forwardee = || Element::new(cm::FORWARDEES).with(Element::new(cm::FORWARDEE).with(t(cm::EMAIL, "alice@example.com")));
    assert_eq!(v16(fwd(vec![Element::new(cm::SAVE_IN_SENT_ITEMS), one_forwardee()])).await.as_deref(), Some("178"));
    assert_eq!(v16(fwd(vec![])).await.as_deref(), Some("179"));
    assert_eq!(v16(fwd(vec![Element::new(cm::FORWARDEES)])).await.as_deref(), Some("179"));

    // An AccountId that is no GUID: the message goes out, then 166 (14.1).
    let acc = Element::new(cm::SEND_MAIL).with(t(cm::CLIENT_ID, "acc")).with(t(cm::ACCOUNT_ID, "not-a-guid")).with(m());
    assert_eq!(status(e.cmd("SendMail", &acc).await).as_deref(), Some("166"));
    assert_eq!(sent_to_alice().await, 3);
    let acc_ok = Element::new(cm::SEND_MAIL).with(t(cm::CLIENT_ID, "acc2")).with(t(cm::ACCOUNT_ID, "6f9619ff-8b86-d011-b42d-00cf4fc964ff")).with(m());
    assert!(e.cmd("SendMail", &acc_ok).await.body.is_empty());
}

// ---------------------------------------------------------------------- ItemOperations multipart and attachment options
#[tokio::test]
async fn item_operations_multipart_and_attachment_options() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let (_, c) = prime(&e, &inbox_id, vec![]).await;
    let ad = c.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().find(a::APPLICATION_DATA).unwrap().clone();
    let fr = ad.find(ab::ATTACHMENTS).unwrap().find(ab::ATTACHMENT).unwrap().text_of(ab::FILE_REFERENCE).unwrap().to_owned();

    let multipart = |body: &Element| {
        let mut req = Env::post_req("bob@example.com", "ItemOperations", "14.1", "DEV1", Some(body));
        req.headers_mut().insert("MS-ASAcceptMultiPart", "T".parse().unwrap());
        req
    };
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize;
    let fetch_att = |range: Option<&str>| {
        let mut f = Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(ab::FILE_REFERENCE, &fr));
        if let Some(r) = range {
            f.push(Element::new(io::OPTIONS).with(t(io::RANGE, r)));
        }
        Element::new(io::ITEM_OPERATIONS).with(f)
    };

    // The attachment travels as part 1; the document is part 0 and names it with `Part` in place of `Data`.
    let r = e.send(multipart(&fetch_att(Some("0-4")))).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers.get(header::CONTENT_TYPE).unwrap(), "application/vnd.ms-sync.multipart");
    assert_eq!(u32_at(&r.body, 0), 2);
    let (off0, len0, off1, len1) = (u32_at(&r.body, 4), u32_at(&r.body, 8), u32_at(&r.body, 12), u32_at(&r.body, 16));
    assert_eq!(off0, 4 + 2 * 8);
    assert_eq!(off1, off0 + len0);
    assert_eq!(&r.body[off1..off1 + len1], b"Hello");
    let doc = decode(&r.body[off0..off0 + len0]).unwrap();
    let props = doc.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().find(io::PROPERTIES).unwrap();
    assert_eq!(props.text_of(io::PART), Some("1"));
    assert!(!props.has(io::DATA));
    assert_eq!(props.text_of(io::TOTAL), Some("11"));
    let order: Vec<_> = props.children.iter().map(|c| c.tag).collect();
    assert_eq!(order, [io::RANGE, io::TOTAL, ab::CONTENT_TYPE, io::PART]);

    // Without the header (or with "F") the answer is the plain document.
    let mut req = Env::post_req("bob@example.com", "ItemOperations", "14.1", "DEV1", Some(&fetch_att(None)));
    req.headers_mut().insert("MS-ASAcceptMultiPart", "F".parse().unwrap());
    assert_eq!(e.send(req).await.xml().text_of(io::STATUS), Some("1"));

    // An item fetch moves the body text into a part of its own.
    let item_fetch = Element::new(io::ITEM_OPERATIONS).with(
        Element::new(io::FETCH)
            .with(t(io::STORE, "Mailbox"))
            .with(t(a::SERVER_ID, format!("{inbox_id}:1")))
            .with(t(a::COLLECTION_ID, &inbox_id))
            .with(Element::new(io::OPTIONS).with(Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 1)))),
    );
    let r = e.send(multipart(&item_fetch)).await;
    let n = u32_at(&r.body, 0);
    assert_eq!(n, 2);
    let (off0, len0, off1, len1) = (u32_at(&r.body, 4), u32_at(&r.body, 8), u32_at(&r.body, 12), u32_at(&r.body, 16));
    let doc = decode(&r.body[off0..off0 + len0]).unwrap();
    let body = doc.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().find(io::PROPERTIES).unwrap().find(ab::BODY).unwrap();
    assert_eq!(body.text_of(io::PART), Some("1"));
    assert!(!body.has(ab::DATA));
    assert!(String::from_utf8_lossy(&r.body[off1..off1 + len1]).contains("See attached"));

    // More than MaxRetrievedItems operations is Status 11, still in the multipart form (the document alone).
    let many = Element::new(io::ITEM_OPERATIONS).with_all((0..101).map(|_| Element::new(io::FETCH).with(t(io::STORE, "Mailbox"))));
    let r = e.send(multipart(&many)).await;
    assert_eq!(u32_at(&r.body, 0), 1);
    assert_eq!(decode(&r.body[12..12 + u32_at(&r.body, 8)]).unwrap().text_of(io::STATUS), Some("11"));

    // The attachment provider knows only Range and RightsManagementSupport (0|1); the reference is repeated only when
    // it came before the bad child.
    let first = |r: &Element| r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().clone();
    let bad_opt = Element::new(io::ITEM_OPERATIONS).with(
        Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(ab::FILE_REFERENCE, &fr)).with(Element::new(io::OPTIONS).with(Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 1)))),
    );
    let f = first(&e.cmd("ItemOperations", &bad_opt).await.xml());
    assert_eq!((f.text_of(io::STATUS), f.text_of(ab::FILE_REFERENCE)), (Some("2"), Some(fr.as_str())));
    let ref_after = Element::new(io::ITEM_OPERATIONS).with(
        Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(Element::new(io::OPTIONS).with(t(io::USER_NAME, "x"))).with(t(ab::FILE_REFERENCE, &fr)),
    );
    let f = first(&e.cmd("ItemOperations", &ref_after).await.xml());
    assert_eq!((f.text_of(io::STATUS), f.has(ab::FILE_REFERENCE)), (Some("2"), false));
    let min_over_max = first(&e.cmd("ItemOperations", &fetch_att(Some("5-2"))).await.xml());
    assert_eq!(min_over_max.text_of(io::STATUS), Some("8"));

    // EmptyFolderContents: an Options element before CollectionId is bad without echoing it; the result repeats the id.
    let empty = |ch: Vec<Element>| Element::new(io::ITEM_OPERATIONS).with(Element::new(io::EMPTY_FOLDER_CONTENTS).with_all(ch));
    let r = e.cmd("ItemOperations", &empty(vec![Element::new(io::OPTIONS).with(t(io::RANGE, "0-1")), t(a::COLLECTION_ID, &inbox_id)])).await.xml();
    let f = r.find(io::RESPONSE).unwrap().find(io::EMPTY_FOLDER_CONTENTS).unwrap();
    assert_eq!((f.text_of(io::STATUS), f.has(a::COLLECTION_ID)), (Some("2"), false));
    let r = e.cmd("ItemOperations", &empty(vec![t(a::COLLECTION_ID, &inbox_id)])).await.xml();
    let f = r.find(io::RESPONSE).unwrap().find(io::EMPTY_FOLDER_CONTENTS).unwrap();
    assert_eq!((f.text_of(io::STATUS), f.text_of(a::COLLECTION_ID)), (Some("1"), Some(inbox_id.as_str())));
    assert!(e.store.items(e.bob, inbox.id).await.unwrap().is_empty());
}


#[tokio::test]
async fn meeting_response_takes_a_long_id_and_caps_the_requests_at_100() {
    use ex_wbxml::tags::{meetingresponse as mr, search as sr};
    let e = env().await;
    e.invite("Planning", false).await;
    let (cid, sid, _) = first_add(&e, "14.1", "Inbox").await;
    // A LongId (the id a Search result carries) answers like a
    // CollectionId/RequestId pair, with LongId echoed in the Result.
    let long = e_long_id(&sid);
    let lreq = Element::new(mr::REQUEST).with(t(mr::USER_RESPONSE, 1)).with(t(sr::LONG_ID, &long));
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![lreq])).await.xml();
    let res = r.find(mr::RESULT).unwrap();
    assert_eq!((res.text_of(sr::LONG_ID), res.text_of(mr::STATUS), res.has(mr::REQUEST_ID)), (Some(long.as_str()), Some("1"), false));
    assert!(res.has(mr::CAL_ID));
    let _ = cid;
    // One that names nothing is status 2.
    let bad = Element::new(mr::REQUEST).with(t(mr::USER_RESPONSE, 1)).with(t(sr::LONG_ID, "garbage"));
    let r = e.cmd("MeetingResponse", &meeting_resp(vec![bad])).await.xml();
    let res = r.find(mr::RESULT).unwrap();
    assert_eq!((res.text_of(sr::LONG_ID), res.text_of(mr::STATUS)), (Some("garbage"), Some("2")));
    // MaxRetrievedItems is 100: the hundredth request is already too many (a bare HTTP 400), 99 are answered.
    let many = |n: usize| meeting_resp((0..n).map(|i| meeting_req("1", &format!("1:{}", i + 1000), 1, vec![])).collect());
    // (From 14.0 on the 400 / InvalidXML 101 is answered in the body: HTTP 200 and `Status` 101.)
    let r = e.cmd("MeetingResponse", &many(100)).await.xml();
    assert_eq!((r.text_of(mr::STATUS), r.has(mr::RESULT)), (Some("101"), false));
    let r = e.cmd("MeetingResponse", &many(99)).await.xml();
    assert_eq!(r.find_all(mr::RESULT).count(), 99);
}

/// The `LongId` a Search result gives an item: `<collection>%3a<n>` of its ServerId.
fn e_long_id(server_id: &str) -> String {
    server_id.replacen(':', "%3a", 1)
}

#[tokio::test]
async fn item_operations_attachment_range_and_rights_management_follow_the_original() {
    use ex_wbxml::tags::rightsmanagement as rm;
    let e = env().await;
    let ids = folder_ids(&e).await;
    let inbox_id = ids["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    let (_, c) = prime(&e, &inbox_id, vec![]).await;
    let ad = c.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().find(a::APPLICATION_DATA).unwrap().clone();
    let fr = ad.find(ab::ATTACHMENTS).unwrap().find(ab::ATTACHMENT).unwrap().text_of(ab::FILE_REFERENCE).unwrap().to_owned();
    let fetch_att = |range: &str| {
        Element::new(io::ITEM_OPERATIONS).with(Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(ab::FILE_REFERENCE, &fr)).with(Element::new(io::OPTIONS).with(t(io::RANGE, range))))
    };
    assert_eq!(e.cmd("ItemOperations", &fetch_att("0-99999999999")).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    let r = e.cmd("ItemOperations", &fetch_att("5-2")).await.xml();
    assert_eq!(r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().text_of(io::STATUS), Some("8"));
    let r = e.cmd("ItemOperations", &fetch_att("50-60")).await.xml();
    assert_eq!(r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().text_of(io::STATUS), Some("8"));

    let (cid, sid) = (inbox_id.clone(), c.find(a::COMMANDS).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned());
    let item_fetch = |extra: Vec<Element>, opts: Option<Element>| {
        let mut f = Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(a::COLLECTION_ID, &cid)).with(t(a::SERVER_ID, &sid)).with_all(extra);
        if let Some(o) = opts {
            f.push(o);
        }
        Element::new(io::ITEM_OPERATIONS).with(f)
    };
    let r = e.cmd("ItemOperations", &item_fetch(vec![t(rm::REMOVE_RIGHTS_MANAGEMENT_PROTECTION, 1)], None)).await.xml();
    let f = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap();
    assert_eq!((f.text_of(io::STATUS), f.text_of(a::COLLECTION_ID), f.text_of(a::SERVER_ID)), (Some("2"), Some(cid.as_str()), Some(sid.as_str())));
    assert_eq!(e.cmd("ItemOperations", &item_fetch(vec![t(rm::REMOVE_RIGHTS_MANAGEMENT_PROTECTION, 7)], None)).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    // With the support option the item is not IRM protected, and this server has no rights management: 168.
    let support = Element::new(io::OPTIONS).with(t(rm::RIGHTS_MANAGEMENT_SUPPORT, 1));
    let r = e.cmd("ItemOperations", &item_fetch(vec![t(rm::REMOVE_RIGHTS_MANAGEMENT_PROTECTION, 1)], Some(support))).await.xml();
    assert_eq!(r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().text_of(io::STATUS), Some("168"));
}

#[tokio::test]
async fn gal_search_range_and_picture_options_follow_the_original() {
    use ex_wbxml::tags::{gal, search as sr};
    let e = env().await;
    let q = |opts: Vec<Element>| Element::new(sr::SEARCH).with(Element::new(sr::STORE).with(t(sr::NAME, "GAL")).with(t(sr::QUERY, "alic")).with(Element::new(sr::OPTIONS).with_all(opts)));
    // Range: digits that overflow int.Parse are an unhandled 500; a start past the end is 2.
    assert_eq!(e.cmd("Search", &q(vec![t(sr::RANGE, "0-99999999999")])).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    let r = e.cmd("Search", &q(vec![t(sr::RANGE, "3-1")])).await.xml();
    assert_eq!(r.path(&[sr::RESPONSE, sr::STORE, sr::STATUS]).and_then(|s| s.as_str()), Some("2"));
    // PictureOptions.Parse: MaxResolution is a UserPhotoResolution (0-8), anything else throws in GetUserPhotoSize (500);
    // an unknown child is a protocol error.
    let pic = |c: Element| q(vec![Element::new(sr::PICTURE).with(c)]);
    assert_eq!(e.cmd("Search", &pic(t(sr::MAX_RESOLUTION, 9))).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    let r = e.cmd("Search", &pic(t(sr::MAX_RESOLUTION, 4))).await.xml();
    let props = r.path(&[sr::RESPONSE, sr::STORE]).unwrap().find(sr::RESULT).unwrap().find(sr::PROPERTIES).unwrap();
    assert_eq!(props.find(gal::PICTURE).unwrap().text_of(gal::STATUS), Some("173"));
    let r = e.cmd("Search", &pic(t(sr::RANGE, "0-1"))).await.xml();
    assert_eq!(r.path(&[sr::RESPONSE, sr::STORE, sr::STATUS]).and_then(|s| s.as_str()), Some("2"));
}

#[tokio::test]
async fn resolve_recipients_resolves_contacts_after_the_directory() {
    use ex_wbxml::tags::resolverecipients as rr;
    let e = env().await;
    let folder = e.store.folder_by_role(e.bob, FolderRole::Contacts).await.unwrap();
    let props = serde_json::json!({"display_name": "Zed Zimmer", "given_name": "Zed", "surname": "Zimmer", "emails": {"EmailAddress1": "zed@elsewhere.test"}});
    e.store.create_item(e.bob, folder.id, ex_store::NewItem { item_class: "IPM.Contact".into(), subject: "Zed Zimmer".into(), props, ..Default::default() }).await.unwrap();
    // No directory entry: the one contact is an exact match, Type 2.
    let r = e.cmd("ResolveRecipients", &rr_req(&["zimmer"], vec![])).await.xml();
    let resp = r.find(rr::RESPONSE).unwrap();
    assert_eq!((resp.text_of(rr::STATUS), resp.text_of(rr::RECIPIENT_COUNT)), (Some("1"), Some("1")));
    let rec = resp.find(rr::RECIPIENT).unwrap();
    assert_eq!((rec.text_of(rr::TYPE), rec.text_of(rr::EMAIL_ADDRESS), rec.text_of(rr::DISPLAY_NAME)), (Some("2"), Some("zed@elsewhere.test"), Some("Zed Zimmer")));
    // "Name <address>" is looked up by its address.
    let r = e.cmd("ResolveRecipients", &rr_req(&["Alice <alice@example.com>"], vec![])).await.xml();
    let resp = r.find(rr::RESPONSE).unwrap();
    assert_eq!((resp.text_of(rr::STATUS), resp.find(rr::RECIPIENT).unwrap().text_of(rr::TYPE)), (Some("1"), Some("1")));
    // Picture: a MaxResolution outside the nine resolutions is an unhandled exception (500).
    let bad = vec![Element::new(rr::PICTURE).with(t(rr::MAX_RESOLUTION, 9))];
    assert_eq!(e.cmd("ResolveRecipients", &rr_req(&["alice@example.com"], bad)).await.status, StatusCode::INTERNAL_SERVER_ERROR);
}

// ---------------------------------------------------------------------- Settings/TimeZoneOffsets and Rules, RunRule

#[tokio::test]
async fn settings_time_zone_offsets() {
    let e = env().await;
    let get = |start: Option<&str>, end: Option<&str>| {
        let mut g = Element::new(se::GET);
        if let Some(s) = start {
            g.push(t(se::START_TIME, s));
        }
        if let Some(x) = end {
            g.push(t(se::END_TIME, x));
        }
        Element::new(se::SETTINGS).with(Element::new(se::TIME_ZONE_OFFSETS).with(g))
    };
    let status = |r: &Element| r.find(se::TIME_ZONE_OFFSETS).and_then(|z| z.text_of(se::STATUS)).map(str::to_owned);
    for (req, want) in [
        (get(Some("2026-01-01 00:00:00.000Z"), Some("2026-12-31T00:00:00.000Z")), "180"),
        (get(Some("2026-01-01T00:00:00.000Z"), Some("2026-12-31T00:00:00.000X")), "181"),
        (get(Some("2026-01-01T00:00:00.000Z"), Some("2025-01-01T00:00:00.000Z")), "182"),
        (get(Some("2026-01-01T00:00:00.000Z"), Some("2126-01-02T00:00:00.000Z")), "182"),
    ] {
        let r = e.cmd_v("16.1", "Settings", &req).await.xml();
        assert_eq!((r.text_of(se::STATUS), status(&r).as_deref()), (Some("1"), Some(want)));
        assert!(!r.find(se::TIME_ZONE_OFFSETS).unwrap().has(se::GET));
    }
    let r = e.cmd_v("16.1", "Settings", &get(Some("2026-01-01T00:00:00.000Z"), Some("2026-12-31T00:00:00.000Z"))).await.xml();
    assert_eq!(status(&r).as_deref(), Some("1"));
    let zones = r.find(se::TIME_ZONE_OFFSETS).unwrap().find(se::GET).unwrap().find(se::TIME_ZONE_OFFSETS).unwrap();
    let zone = |name: &str| {
        zones.find_all(se::TIME_ZONE_OFFSET).find(|z| z.text_of(se::TIME_ZONE_ID) == Some(name)).unwrap_or_else(|| panic!("{name} missing")).find(se::TIME_ZONE_RANGES).unwrap()
    };
    let ranges = |name: &str| -> Vec<(String, String)> {
        zone(name).find_all(se::TIME_ZONE_RANGE).map(|r| (r.text_of(se::UTC_TIME).unwrap().to_owned(), r.text_of(se::OFFSET).unwrap().to_owned())).collect()
    };
    assert_eq!(ranges("UTC"), vec![("2026-01-01T00:00:00.000Z".to_owned(), "0".to_owned())]);
    // Pacific time: -480 in winter, -420 from the second Sunday of March (10:00 UTC) to the first Sunday of November.
    assert_eq!(
        ranges("Pacific Standard Time"),
        vec![
            ("2026-01-01T00:00:00.000Z".to_owned(), "-480".to_owned()),
            ("2026-03-08T10:00:00.000Z".to_owned(), "-420".to_owned()),
            ("2026-11-01T09:00:00.000Z".to_owned(), "-480".to_owned()),
        ]
    );
    // 2027 (Windows registry rules, as the lab answers them): the `23:59:59.999` transitions keep their milliseconds.
    let r = e.cmd_v("16.1", "Settings", &get(Some("2027-01-01T00:00:00.000Z"), Some("2027-12-31T00:00:00.000Z"))).await.xml();
    let zones = r.find(se::TIME_ZONE_OFFSETS).unwrap().find(se::GET).unwrap().find(se::TIME_ZONE_OFFSETS).unwrap();
    let r27 = |name: &str| -> Vec<(String, String)> {
        let z = zones.find_all(se::TIME_ZONE_OFFSET).find(|z| z.text_of(se::TIME_ZONE_ID) == Some(name)).unwrap();
        z.find(se::TIME_ZONE_RANGES).unwrap().find_all(se::TIME_ZONE_RANGE).map(|r| (r.text_of(se::UTC_TIME).unwrap().to_owned(), r.text_of(se::OFFSET).unwrap().to_owned())).collect()
    };
    let pair = |a: &str, b: &str| (a.to_owned(), b.to_owned());
    assert_eq!(
        r27("Pacific SA Standard Time"),
        vec![pair("2027-01-01T00:00:00.000Z", "-180"), pair("2027-04-04T02:59:59.999Z", "-240"), pair("2027-09-05T03:59:59.999Z", "-180")]
    );
    assert_eq!(
        r27("Egypt Standard Time"),
        vec![pair("2027-01-01T00:00:00.000Z", "120"), pair("2027-04-29T22:00:00.000Z", "180"), pair("2027-10-28T20:59:59.999Z", "120")]
    );
    assert_eq!(
        r27("Kamchatka Standard Time"),
        vec![pair("2027-01-01T00:00:00.000Z", "720"), pair("2027-03-27T14:00:00.000Z", "780"), pair("2027-10-30T14:00:00.000Z", "720")]
    );
    // Without Get nothing is answered for the setting.
    // The request schema (settings-request.xsd v16.1): a TimeZoneOffsets without Get, a missing or not 24 characters long
    // StartTime / EndTime, and the setting before 16.1 are Settings status 2 (lab).
    for req in [
        Element::new(se::SETTINGS).with(Element::new(se::TIME_ZONE_OFFSETS)),
        get(None, Some("2026-12-31T00:00:00.000Z")),
        get(Some("2026-01-01T00:00:00.000Z"), None),
        get(Some("2026-01-01T00:00:00Z"), Some("2026-12-31T00:00:00.000Z")),
    ] {
        let r = e.cmd_v("16.1", "Settings", &req).await.xml();
        assert_eq!((r.text_of(se::STATUS), r.has(se::TIME_ZONE_OFFSETS)), (Some("2"), false));
    }
    let r = e.cmd_v("14.1", "Settings", &get(Some("2026-01-01T00:00:00.000Z"), Some("2026-12-31T00:00:00.000Z"))).await.xml();
    assert_eq!((r.text_of(se::STATUS), r.has(se::TIME_ZONE_OFFSETS)), (Some("2"), false));
}

#[tokio::test]
async fn settings_rules_and_run_rule_need_the_consumer_rules_extension() {
    let e = env().await;
    let req = Element::new(se::SETTINGS)
        .with(Element::new(se::USER_INFORMATION).with(Element::new(se::GET)))
        .with(Element::new(se::RULES).with(Element::new(se::ADD).with(Element::new(se::RULE))));
    let r = e.cmd("Settings", &req).await.xml();
    assert_eq!((r.text_of(se::STATUS), r.has(se::USER_INFORMATION), r.has(se::RULES)), (Some("2"), false, false));
    let ids = folder_ids(&e).await;
    let req = Element::new(io::ITEM_OPERATIONS).with(Element::new(io::RUN_RULE).with(t(io::STORE, "Mailbox")).with(t(a::COLLECTION_ID, &ids["Inbox"])));
    let r = e.cmd("ItemOperations", &req).await.xml();
    assert_eq!((r.text_of(io::STATUS), r.has(io::RESPONSE)), (Some("2"), false));
}

#[tokio::test]
async fn item_operations_entity_attachment_references() {
    let e = env().await;
    let fetch = |version: &str, fr: &str| {
        let req = Element::new(io::ITEM_OPERATIONS).with(Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with(t(ab::FILE_REFERENCE, fr)));
        let e = &e;
        let version = version.to_owned();
        async move {
            let r = e.cmd_v(&version, "ItemOperations", &req).await.xml();
            r.find(io::RESPONSE).and_then(|x| x.find(io::FETCH)).and_then(|f| f.text_of(io::STATUS)).map(str::to_owned)
        }
    };
    assert_eq!(fetch("16.1", "16%3aE%3aAAMk%3aAAA%3d").await.as_deref(), Some("6"));
    assert_eq!(fetch("16.1", "16%3aE%3anot-base64!%3aAAA").await.as_deref(), Some("15"));
    assert_eq!(fetch("16.1", "16%3aE%3aAAMk").await.as_deref(), Some("15"));
    // Before 16.0 the reference goes to the ordinary attachment provider.
    assert_eq!(fetch("14.1", "16%3aE%3aAAMk%3aAAA%3d").await.as_deref(), Some("15"));
}

/// Lab comparison of Calendar/Contacts/Tasks/Notes (tests/live/eas_compare_pimops.py): a task's recurrence starts at its first
/// occurrence (`Recurrence` constructor, `GetNthOccurrence(start, 1)`).
#[tokio::test]
async fn task_recurrence_start_is_the_first_occurrence() {
    use ex_wbxml::tags::tasks;
    let e = env().await;
    let ids = folder_ids(&e).await;
    let tid = ids["Tasks"].clone();
    // 2026-12-10 is a Thursday; the weekly Monday series starts on Monday 2026-12-14.
    let rec = Element::new(tasks::RECURRENCE)
        .with(t(tasks::START, "2026-12-10T08:00:00.000Z"))
        .with(t(tasks::TYPE, 1))
        .with(t(tasks::INTERVAL, 1))
        .with(t(tasks::DAY_OF_WEEK, 2))
        .with(t(tasks::REGENERATE, 0))
        .with(t(tasks::DEAD_OCCUR, 0))
        .with(t(tasks::OCCURRENCES, 5));
    let ad = Element::new(a::APPLICATION_DATA)
        .with(t(tasks::SUBJECT, "Weekly"))
        .with(t(tasks::START_DATE, "2026-12-10T00:00:00.000Z"))
        .with(t(tasks::UTC_START_DATE, "2026-12-10T08:00:00.000Z"))
        .with(rec);
    add_item(&e, "14.1", &tid, ad).await;
    let items = read_all(&e, "14.1", &tid).await;
    let r = items[0].find(tasks::RECURRENCE).unwrap();
    assert_eq!(r.text_of(tasks::START), Some("2026-12-14T00:00:00.000Z"));
    assert_eq!(items[0].text_of(tasks::START_DATE), Some("2026-12-10T00:00:00.000Z"));
}

/// Search with `Class` Contacts/Tasks/Notes finds the items (IPM.Contact, IPM.Task and IPM.StickyNote are not mail:
/// `EmailPrototypeSchemaState.supportedClassTypes`).
#[tokio::test]
async fn mailbox_search_finds_contact_task_and_note_items() {
    use ex_wbxml::tags::{contacts as co, notes, search as sr, tasks};
    let e = env().await;
    let ids = folder_ids(&e).await;
    for (class, ad) in [
        ("Contacts", Element::new(a::APPLICATION_DATA).with(t(co::FIRST_NAME, "Zebrawalk")).with(t(co::LAST_NAME, "Chan"))),
        ("Tasks", Element::new(a::APPLICATION_DATA).with(t(tasks::SUBJECT, "zebrawalk task"))),
        ("Notes", Element::new(a::APPLICATION_DATA).with(t(notes::SUBJECT, "zebrawalk note")).with(t(notes::MESSAGE_CLASS, "IPM.StickyNote"))),
    ] {
        add_item(&e, "14.1", &ids[class], ad).await;
        let req = mbx_query(&[class], Some(&ids[class]), vec![t(sr::FREE_TEXT, "zebrawalk")], vec![]);
        let r = e.cmd("Search", &req).await.xml();
        let store = r.find(sr::RESPONSE).unwrap().find(sr::STORE).unwrap();
        let result = store.find(sr::RESULT).unwrap();
        assert_eq!(result.text_of(a::CLASS), Some(class), "{class}");
        assert!(result.find(sr::PROPERTIES).is_some_and(|p| !p.children.is_empty()), "{class}");
    }
}

/// A 16.x client's Location address and coordinates are kept and sent back in the lab's order
/// (`AirSyncEnhancedLocationProperty`).
#[tokio::test]
async fn calendar_location_detail_round_trips_in_the_lab_order() {
    let e = env().await;
    let ids = folder_ids(&e).await;
    let cal_id = ids["Calendar"].clone();
    let loc = Element::new(ab::LOCATION).with(t(ab::DISPLAY_NAME, "Cafe Nero")).with(t(ab::STREET, "1 Main St")).with(t(ab::CITY, "Town")).with(t(ab::LATITUDE, "47.5"));
    let ad = Element::new(a::APPLICATION_DATA)
        .with(t(cal::START_TIME, "20261215T150000Z"))
        .with(t(cal::END_TIME, "20261215T160000Z"))
        .with(t(cal::SUBJECT, "Cafe"))
        .with(loc);
    add_item(&e, "16.1", &cal_id, ad).await;
    let items = read_all(&e, "16.1", &cal_id).await;
    let l = items[0].find(ab::LOCATION).unwrap();
    let names: Vec<_> = l.children.iter().map(|c| c.tag).collect();
    assert_eq!(names, vec![ab::STREET, ab::DISPLAY_NAME, ab::LATITUDE, ab::CITY]);
    assert_eq!(l.text_of(ab::STREET), Some("1 Main St"));
}

// ---------------------------------------------------------------------- Settings Oof Set (OofSetting.ProcessSet)

fn oof_msg(who: ex_wbxml::Tag, enabled: i32, text: Option<&str>, body_type: Option<&str>) -> Element {
    let mut m = Element::new(se::OOF_MESSAGE).with(Element::new(who)).with(t(se::ENABLED, enabled));
    if let Some(x) = text {
        m.push(t(se::REPLY_MESSAGE, x));
    }
    if let Some(b) = body_type {
        m.push(t(se::BODY_TYPE, b));
    }
    m
}

/// The status of an Oof Set made of `children`.
async fn oof_set_status(e: &Env, children: Vec<Element>) -> String {
    let r = e.cmd("Settings", &Element::new(se::SETTINGS).with(Element::new(se::OOF).with(Element::new(se::SET).with_all(children)))).await.xml();
    assert_eq!(r.text_of(se::STATUS), Some("1"));
    r.find(se::OOF).unwrap().text_of(se::STATUS).unwrap().to_owned()
}

#[tokio::test]
async fn oof_set_converts_text_and_applies_the_conflict_rules() {
    use se::{APPLIES_TO_EXTERNAL_KNOWN as K, APPLIES_TO_EXTERNAL_UNKNOWN as U, APPLIES_TO_INTERNAL as I};
    let e = env().await;
    let st = |v: i32| t(se::OOF_STATE, v);
    // TEXT becomes the HTML document of the TextToHtml converter; the stored text is HTML.
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(I, 1, Some("a <b> & c\r\nline 2"), Some("TEXT"))]).await, "1");
    let oof = ex_pim::Oof::load(&e.store, e.bob).await.unwrap();
    assert!(oof.internal_reply.starts_with("<html><head><meta name=\"Generator\""), "{}", oof.internal_reply);
    assert!(oof.internal_reply.contains("<div class=\"PlainText\">a &lt;b&gt; &amp; c<br>\nline 2</div>"), "{}", oof.internal_reply);
    assert!(!oof.internal_reply.contains('\r'));
    // HTML is stored as it is; Enabled 0 clears the message.
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(I, 1, Some("<p>x</p>"), Some("html"))]).await, "1");
    assert_eq!(ex_pim::Oof::load(&e.store, e.bob).await.unwrap().internal_reply, "<p>x</p>");
    assert_eq!(oof_set_status(&e, vec![st(0), oof_msg(I, 0, Some("ignored"), Some("HTML"))]).await, "1");
    assert_eq!(ex_pim::Oof::load(&e.store, e.bob).await.unwrap().internal_reply, "");
    // The validation order and statuses; none of them saves.
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(I, 1, Some("kept"), Some("HTML")), oof_msg(I, 1, Some("again"), Some("HTML"))]).await, "6");
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(K, 1, Some("a"), Some("HTML")), oof_msg(K, 1, Some("a"), Some("HTML"))]).await, "6");
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(K, 1, Some("a"), Some("HTML")), oof_msg(U, 1, Some("b"), Some("HTML"))]).await, "6");
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(U, 1, Some("b"), Some("HTML")), oof_msg(K, 0, Some("b"), Some("HTML"))]).await, "6");
    assert_eq!(oof_set_status(&e, vec![st(3)]).await, "2");
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(I, 1, Some("x"), None)]).await, "2");
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(I, 1, Some("x"), Some("RTF"))]).await, "5");
    assert_eq!(oof_set_status(&e, vec![st(0), t(se::START_TIME, "2030-01-01T00:00:00.000Z")]).await, "2");
    assert_eq!(oof_set_status(&e, vec![st(0), t(se::START_TIME, "2030-01-01T00:00:00Z"), t(se::END_TIME, "2030-01-02T00:00:00.000Z")]).await, "5");
    assert_eq!(oof_set_status(&e, vec![st(2), t(se::START_TIME, "2020-01-01T00:00:00.000Z"), t(se::END_TIME, "2020-01-02T00:00:00.000Z")]).await, "6");
    assert_eq!(oof_set_status(&e, vec![st(2), t(se::START_TIME, "2030-01-02T00:00:00.000Z"), t(se::END_TIME, "2030-01-01T00:00:00.000Z")]).await, "6");
    assert_eq!(oof_set_status(&e, vec![st(2)]).await, "1", "a scheduled setting without a window gets the default one (now, +24 h)");
    assert_eq!(ex_pim::Oof::load(&e.store, e.bob).await.unwrap().internal_reply, "", "a failed Set saves nothing");
    // known and unknown in one message, then the audience rules.
    let both = Element::new(se::OOF_MESSAGE).with(Element::new(K)).with(Element::new(U)).with(t(se::ENABLED, 1)).with(t(se::REPLY_MESSAGE, "ext")).with(t(se::BODY_TYPE, "HTML"));
    assert_eq!(oof_set_status(&e, vec![st(1), both]).await, "1");
    let oof = ex_pim::Oof::load(&e.store, e.bob).await.unwrap();
    assert_eq!((oof.external_audience, oof.external_reply.as_str()), (ex_pim::Audience::All, "ext"));
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(K, 1, Some("ext"), Some("HTML")), oof_msg(U, 0, None, None)]).await, "1");
    assert_eq!(ex_pim::Oof::load(&e.store, e.bob).await.unwrap().external_audience, ex_pim::Audience::Known);
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(K, 1, Some("same"), Some("HTML")), oof_msg(U, 1, Some("same"), Some("HTML"))]).await, "1");
    // A scheduled window in the future is kept; a window of a disabled setting reads back as this hour + 24 h.
    assert_eq!(oof_set_status(&e, vec![st(2), t(se::START_TIME, "2030-01-01T00:00:00.000Z"), t(se::END_TIME, "2030-01-02T00:00:00.000Z")]).await, "1");
    let get = || Element::new(se::SETTINGS).with(Element::new(se::OOF).with(Element::new(se::GET).with(t(se::BODY_TYPE, "HTML"))));
    let r = e.cmd("Settings", &get()).await.xml();
    assert_eq!(r.find(se::OOF).unwrap().find(se::GET).unwrap().text_of(se::START_TIME), Some("2030-01-01T00:00:00.000Z"));
    assert_eq!(oof_set_status(&e, vec![st(0)]).await, "1");
    let r = e.cmd("Settings", &get()).await.xml();
    let g = r.find(se::OOF).unwrap().find(se::GET).unwrap();
    let (s, en) = (g.text_of(se::START_TIME).unwrap(), g.text_of(se::END_TIME).unwrap());
    let parse = |x: &str| chrono::DateTime::parse_from_rfc3339(x).unwrap().with_timezone(&chrono::Utc);
    assert_eq!((parse(en) - parse(s)).num_hours(), 24);
    assert!(s.ends_with(":00:00.000Z"), "{s}");
    assert!((chrono::Utc::now() - parse(s)).num_minutes() < 61, "{s}");
}

// ---------------------------------------------------------------------- 16.1 self-contained ServerIds

fn fetch_by_id(cid: &str, sid: &str) -> Element {
    Element::new(io::ITEM_OPERATIONS).with(
        Element::new(io::FETCH)
            .with(t(io::STORE, "Mailbox"))
            .with(t(a::SERVER_ID, sid))
            .with(t(a::COLLECTION_ID, cid))
            .with(Element::new(io::OPTIONS).with(Element::new(ab::BODY_PREFERENCE).with(t(ab::TYPE, 1)))),
    )
}

fn fetch_status(r: &Element) -> String {
    r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap().text_of(io::STATUS).unwrap().to_owned()
}

/// With persistent ids (FolderSync at AirSync 16.1) the item ServerId is
/// `IdConverter.GetServerIdFromStoreObjectId` (UrlTokenEncode of the folder and message long-term ids); before 16.1 it is the
/// `ItemIdMapping` text. `MailboxItemFetchProvider.GetStoreObjectId` decodes it without the CollectionId's sync state.
#[tokio::test]
async fn sixteen_one_server_ids_are_self_contained() {
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let (cid, sid, _) = first_add(&e, "16.1", "Inbox").await;
    assert!(!sid.contains(':') && sid.len() == 60 && sid.ends_with('1'), "{sid}");
    // The collection ids stay short numbers.
    assert!(cid.chars().all(|c| c.is_ascii_digit()), "{cid}");
    // An unknown or another collection still finds the item.
    for other in [cid.as_str(), "9999", "0"] {
        let r = e.cmd_v("16.1", "ItemOperations", &fetch_by_id(other, &sid)).await.xml();
        assert_eq!(fetch_status(&r), "1", "CollectionId {other}");
        let f = r.find(io::RESPONSE).unwrap().find(io::FETCH).unwrap();
        assert_eq!(f.find(io::PROPERTIES).unwrap().text_of(em::SUBJECT), Some("Hello there"));
        assert_eq!(f.text_of(a::SERVER_ID), Some(sid.as_str()));
    }
    // Another mailbox's id and a corrupt one are 6.
    let alice = e.send(Env::post_req("alice@example.com", "ItemOperations", "16.1", "DEV1", Some(&fetch_by_id(&cid, &sid)))).await.xml();
    assert_eq!(fetch_status(&alice), "6");
    let mangled = format!("{}A{}", &sid[..10], &sid[11..]);
    assert_eq!(fetch_status(&e.cmd_v("16.1", "ItemOperations", &fetch_by_id(&cid, &mangled)).await.xml()), "6");
    // Before 16.1 the id is not understood.
    for v in ["14.1", "16.0"] {
        assert_eq!(fetch_status(&e.cmd_v(v, "ItemOperations", &fetch_by_id(&cid, &sid)).await.xml()), "6", "{v}");
    }
    // SmartReply names the source by FolderId and ItemId; the folder does not matter for a self-contained id.
    let mime = "From: bob@example.com\r\nTo: alice@example.com\r\nSubject: RE: Hello there\r\nContent-Type: text/plain\r\n\r\nAnswer\r\n";
    let reply = |folder: &str, item: &str| {
        Element::new(cm::SMART_REPLY)
            .with(t(cm::CLIENT_ID, "r1"))
            .with(Element::new(cm::SOURCE).with(t(cm::FOLDER_ID, folder)).with(t(cm::ITEM_ID, item)))
            .with(Element::opaque(cm::MIME, mime))
    };
    let r = e.cmd_v("16.1", "SmartReply", &reply("9999", &sid)).await;
    assert!(r.body.is_empty(), "{:?}", String::from_utf8_lossy(&r.body));
    let alice_inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
    assert_eq!(e.store.items(e.alice, alice_inbox.id).await.unwrap().len(), 1);
}

/// MeetingResponse and MoveItems take the self-contained id too, and answer the calendar item / destination with one.
#[tokio::test]
async fn sixteen_one_meeting_response_and_moveitems_use_self_contained_ids() {
    use ex_wbxml::tags::meetingresponse as mr;
    let e = env().await;
    e.invite("Planning", false).await;
    let (_, sid, _) = first_add(&e, "16.1", "Inbox").await;
    assert_eq!(sid.len(), 60, "{sid}");
    let r = e.cmd_v("16.1", "MeetingResponse", &meeting_resp(vec![meeting_req("9999", &sid, 1, vec![])])).await.xml();
    let res = r.find(mr::RESULT).unwrap();
    assert_eq!(res.text_of(mr::STATUS), Some("1"), "{res:?}");
    let cal_id = res.text_of(mr::CAL_ID).expect("CalId");
    assert!(cal_id.len() == 60 && !cal_id.contains(':'), "{cal_id}");
}

/// A device keeps the ids it already has: items handed out with the mapping text stay `<short>:<n>` at 16.1, new ones
/// are self-contained; 14.1 and 16.0 always use the mapping text.
#[tokio::test]
async fn older_versions_keep_the_mapping_text_and_a_device_keeps_the_ids_it_has() {
    let e = env().await;
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    for v in ["14.1", "16.0"] {
        let e2 = env().await;
        let inbox2 = e2.store.folder_by_role(e2.bob, FolderRole::Inbox).await.unwrap();
        e2.store.append_message(e2.bob, inbox2.id, MSG, Flags::default(), &[], None).await.unwrap();
        let (cid, sid, _) = first_add(&e2, v, "Inbox").await;
        assert_eq!(sid, format!("{cid}:1"), "{v}");
    }
    e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
    let (cid, sid, _) = first_add(&e, "14.1", "Inbox").await;
    assert_eq!(sid, format!("{cid}:1"));
    e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
    // The 14.1 id is still understood at 16.1.
    let r = e.cmd_v("16.1", "ItemOperations", &fetch_by_id(&cid, &sid)).await.xml();
    assert_eq!(fetch_status(&r), "1");
    assert_eq!(fetch_status(&e.cmd_v("16.1", "ItemOperations", &fetch_by_id("9999", &sid)).await.xml()), "6");
    // A new collection state at 16.1: the item the device has keeps its text id, the new one is self-contained.
    let r = e.cmd_v("16.1", "Sync", &sync_req(vec![coll(0, &cid, vec![])])).await.xml();
    let k = key_of(first_coll(&r));
    let r = e.cmd_v("16.1", "Sync", &sync_req(vec![coll(&k, &cid, vec![t(a::GET_CHANGES, 1), body_opts()])])).await.xml();
    let ids: Vec<String> = first_coll(&r).find(a::COMMANDS).unwrap().find_all(a::ADD).map(|x| x.text_of(a::SERVER_ID).unwrap().to_owned()).collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&format!("{cid}:1")), "{ids:?}");
    assert!(ids.iter().any(|i| i.len() == 60 && !i.contains(':')), "{ids:?}");
}

// ---------------------------------------------------------------------- remote wipe (Clear-MobileDevice)

mod wipe {
    use super::*;
    use ex_directory::shell;

    /// Runs a shell cmdlet against the store and the device state of the test server; `Ok((stdout, stderr))`.
    async fn shell(e: &Env, line: &str) -> Result<(String, String), String> {
        let env = shell::Env {
            hostname: "mail.example.com".into(),
            domains: vec!["example.com".into()],
            hash_password: Box::new(|p| p.to_owned()),
            nt_hash: Box::new(|_| [0; 16]),
            data_dir: e._dir.path().to_path_buf(),
            devices: Some(Arc::new(ex_eas::EasDevices::new(e._dir.path().to_path_buf()))),
            inbox_rules: None,
            dkim: None,
            certificates: None,
        };
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        shell::run(&e.store, &env, &args, &mut out, &mut err).await.map_err(|x| x.0)?;
        Ok((String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()))
    }

    async fn stat(e: &Env, device: &str) -> String {
        let (o, _) = shell(e, "Get-MobileDeviceStatistics -Mailbox bob@example.com").await.unwrap();
        // The Format-List block of the device.
        o.split("\n\n").find(|b| b.contains("DeviceID") && b.lines().any(|l| l.starts_with("DeviceID") && l.ends_with(device))).unwrap_or_else(|| panic!("no {device}: {o}")).to_owned()
    }

    fn field(block: &str, name: &str) -> String {
        block.lines().find_map(|l| l.strip_prefix(name).and_then(|r| r.trim_start().strip_prefix(':')).map(|v| v.trim().to_owned())).unwrap_or_else(|| panic!("no {name} in {block}"))
    }

    async fn at(e: &Env, version: &str, cmd: &str, device: &str, body: Option<&Element>, key: Option<&str>) -> Resp {
        let mut req = Env::post_req("bob@example.com", cmd, version, device, body);
        if let Some(k) = key {
            req.headers_mut().insert("X-MS-PolicyKey", k.parse().unwrap());
        }
        e.send(req).await
    }

    fn provision_phase_one() -> Element {
        Element::new(pr::PROVISION)
            .with(Element::new(se::DEVICE_INFORMATION).with(Element::new(se::SET).with(t(se::MODEL, "iPhone"))))
            .with(Element::new(pr::POLICIES).with(Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML"))))
    }

    fn policy_ack(key: &str) -> Element {
        Element::new(pr::PROVISION).with(Element::new(pr::POLICIES).with(
            Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML")).with(t(pr::POLICY_KEY, key)).with(t(pr::STATUS, 1)),
        ))
    }

    fn wipe_ack(tag: ex_wbxml::Tag, status: u32) -> Element {
        Element::new(pr::PROVISION).with(Element::new(tag).with(t(pr::STATUS, status)))
    }

    /// The device provisions (policy key 1 and 2 of the handshake) and syncs once.
    async fn provisioned(e: &Env, version: &str, device: &str) -> String {
        let r = at(e, version, "Provision", device, Some(&provision_phase_one()), None).await.xml();
        let key = r.path(&[pr::POLICIES, pr::POLICY]).unwrap().text_of(pr::POLICY_KEY).unwrap().to_owned();
        let r = at(e, version, "Provision", device, Some(&policy_ack(&key)), None).await.xml();
        let fin = r.path(&[pr::POLICIES, pr::POLICY]).unwrap().text_of(pr::POLICY_KEY).unwrap().to_owned();
        assert_eq!(at(e, version, "FolderSync", device, Some(&foldersync("0")), Some(&fin)).await.xml().text_of(fh::STATUS), Some("1"));
        fin
    }

    #[tokio::test]
    async fn clear_mobile_device_wipes_the_device_through_provision() {
        let e = env().await;
        let key = provisioned(&e, "14.1", "WIPE1").await;
        let id = "bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}WIPE1";

        // What the administrator sees before: a healthy device that supports the wipe.
        let s = stat(&e, "WIPE1").await;
        assert_eq!(field(&s, "Status"), "DeviceOk");
        assert_eq!(field(&s, "IsRemoteWipeSupported"), "True");
        assert_eq!(field(&s, "ClientVersion"), "14.1");
        assert_eq!(field(&s, "DevicePolicyApplicationStatus"), "AppliedInFull");
        assert!(!field(&s, "LastPolicyUpdateTime").is_empty() && field(&s, "DeviceWipeRequestTime").is_empty());
        let (d, _) = shell(&e, "Get-MobileDevice -Mailbox bob@example.com").await.unwrap();
        assert!(d.contains("iPhone\u{a7}WIPE1") && d.contains("WIPE1"), "{d}");

        // A mailbox the device does not belong to does not list it.
        assert_eq!(shell(&e, "Clear-MobileDevice alice@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}WIPE1 -Confirm:$false").await.unwrap_err(), "The mobile device alice@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}WIPE1 cannot be found.");

        shell(&e, &format!("Clear-MobileDevice {id} -NotificationEmailAddresses alice@example.com -Confirm:$false")).await.unwrap();
        let s = stat(&e, "WIPE1").await;
        assert_eq!(field(&s, "Status"), "DeviceWipePending");
        assert!(!field(&s, "DeviceWipeRequestTime").is_empty() && field(&s, "DeviceWipeSentTime").is_empty());

        // Any command but Provision is refused: Status 140 in the body, a bare 403 / 449 before 14.0.
        let r = at(&e, "14.1", "FolderSync", "WIPE1", Some(&foldersync("0")), Some(&key)).await.xml();
        assert_eq!(r.text_of(fh::STATUS), Some("140"));
        assert_eq!(at(&e, "14.1", "Sync", "WIPE1", Some(&sync_req(vec![])), None).await.xml().text_of(a::STATUS), Some("140"));
        let r = at(&e, "12.1", "FolderSync", "WIPE1", Some(&foldersync("0")), None).await;
        assert_eq!((r.status.as_u16(), r.body.is_empty()), (403, true));
        let r = at(&e, "12.1", "FolderSync", "WIPE1", Some(&foldersync("0")), Some(&key)).await;
        assert_eq!((r.status.as_u16(), r.body.is_empty()), (449, true));
        // ... which did not hand the wipe out: it is still cancellable.
        assert_eq!(field(&stat(&e, "WIPE1").await, "DeviceWipeSentTime"), "");

        // Provision hands out the wipe, after Status.
        let r = at(&e, "14.1", "Provision", "WIPE1", Some(&Element::new(pr::PROVISION)), None).await.xml();
        assert_eq!(r.children.iter().map(|c| c.tag).collect::<Vec<_>>(), [pr::STATUS, pr::REMOTE_WIPE]);
        assert_eq!(r.text_of(pr::STATUS), Some("1"));
        let s = stat(&e, "WIPE1").await;
        assert!(!field(&s, "DeviceWipeSentTime").is_empty());
        // Too late to cancel now.
        let (_, w) = shell(&e, &format!("Clear-MobileDevice {id} -Cancel -Confirm:$false")).await.unwrap();
        assert!(w.contains("The wipe can't be canceled on the device:"), "{w}");
        // The policy phase gives the wipe again, and does not give the policy key.
        let r = at(&e, "14.1", "Provision", "WIPE1", Some(&policy_ack(&key)), None).await.xml();
        assert_eq!(r.children.iter().map(|c| c.tag).collect::<Vec<_>>(), [pr::STATUS, pr::REMOTE_WIPE]);
        assert_eq!(r.text_of(pr::STATUS), Some("2"));
        // The wipe of an other kind was not requested; a failed wipe is no acknowledgement.
        assert_eq!(at(&e, "14.1", "Provision", "WIPE1", Some(&wipe_ack(pr::ACCOUNT_ONLY_REMOTE_WIPE, 1)), None).await.xml().text_of(pr::STATUS), Some("2"));
        let r = at(&e, "14.1", "Provision", "WIPE1", Some(&wipe_ack(pr::REMOTE_WIPE, 2)), None).await.xml();
        assert_eq!((r.text_of(pr::STATUS), r.has(pr::REMOTE_WIPE)), (Some("2"), true));
        assert_eq!(field(&stat(&e, "WIPE1").await, "Status"), "DeviceWipePending");

        // The device wipes itself and says so.
        let r = at(&e, "14.1", "Provision", "WIPE1", Some(&wipe_ack(pr::REMOTE_WIPE, 1)), None).await.xml();
        assert_eq!((r.text_of(pr::STATUS), r.children.len()), (Some("1"), 1));
        let s = stat(&e, "WIPE1").await;
        assert_eq!(field(&s, "Status"), "DeviceWipeSucceeded");
        assert!(!field(&s, "DeviceWipeAckTime").is_empty());
        // The confirmation reaches the owner and the addresses given to the cmdlet.
        let sent = e.store.items(e.bob, e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap().id).await.unwrap();
        assert!(sent.iter().any(|m| m.subject == "Remote Device Wipe Confirmation"), "bob: {:?}", sent.iter().map(|m| &m.subject).collect::<Vec<_>>());
        let sent = e.store.items(e.alice, e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap().id).await.unwrap();
        assert!(sent.iter().any(|m| m.subject == "Remote Device Wipe Confirmation"), "alice");
        // It stays refused: the original only lets the partnership go with Remove-MobileDevice.
        assert_eq!(at(&e, "14.1", "FolderSync", "WIPE1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("140"));
        // The acknowledgement is not accepted twice.
        assert_eq!(at(&e, "14.1", "Provision", "WIPE1", Some(&wipe_ack(pr::REMOTE_WIPE, 1)), None).await.xml().text_of(pr::STATUS), Some("2"));

        // Remove-MobileDevice: the partnership is gone, the device starts over.
        shell(&e, &format!("Remove-MobileDevice {id} -Confirm:$false")).await.unwrap();
        assert_eq!(shell(&e, "Get-MobileDevice -Mailbox bob@example.com").await.unwrap().0, "");
        let r = at(&e, "14.1", "FolderSync", "WIPE1", Some(&foldersync("0")), Some(&key)).await.xml();
        assert_eq!(r.text_of(fh::STATUS), Some("142"), "re-provision: DeviceNotProvisioned");
        let again = provisioned(&e, "14.1", "WIPE1").await;
        assert_ne!(again, key);
        assert_eq!(field(&stat(&e, "WIPE1").await, "Status"), "DeviceOk");
        let (_, _) = shell(&e, &format!("Remove-MobileDevice {id} -Confirm:$false")).await.unwrap();
        assert_eq!(shell(&e, &format!("Remove-MobileDevice {id} -Confirm:$false")).await.unwrap_err(), format!("The mobile device {id} cannot be found."));
    }

    #[tokio::test]
    async fn cancel_before_the_device_syncs_leaves_the_device_alone() {
        let e = env().await;
        let key = provisioned(&e, "14.1", "WIPE2").await;
        let id = "bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}WIPE2";
        shell(&e, &format!("Clear-MobileDevice {id} -Confirm:$false")).await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "WIPE2", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("140"));
        let (_, w) = shell(&e, &format!("Clear-MobileDevice {id} -Cancel -Confirm:$false")).await.unwrap();
        assert_eq!(w, "", "a wipe the device did not see is cancelled");
        assert_eq!(field(&stat(&e, "WIPE2").await, "Status"), "DeviceOk");
        // The device syncs as before and Provision hands out no wipe.
        assert_eq!(at(&e, "14.1", "FolderSync", "WIPE2", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("1"));
        let r = at(&e, "14.1", "Provision", "WIPE2", Some(&Element::new(pr::PROVISION)), None).await.xml();
        assert_eq!(r.children.iter().map(|c| c.tag).collect::<Vec<_>>(), [pr::STATUS]);
        // A new request starts a new wipe.
        shell(&e, &format!("Clear-MobileDevice {id} -Confirm:$false")).await.unwrap();
        assert!(at(&e, "14.1", "Provision", "WIPE2", Some(&Element::new(pr::PROVISION)), None).await.xml().has(pr::REMOTE_WIPE));
    }

    #[tokio::test]
    async fn account_only_wipe_needs_protocol_16_1_and_uses_its_own_element() {
        let e = env().await;
        let old = provisioned(&e, "14.1", "OLD1").await;
        let _ = old;
        let id = |d: &str| format!("bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}{d}");
        assert_eq!(
            shell(&e, &format!("Clear-MobileDevice {} -AccountOnly -Confirm:$false", id("OLD1"))).await.unwrap_err(),
            "EAS Version 16.1 or greator is required and the EAS version of client is 14.1"
        );
        let _ = provisioned(&e, "16.1", "NEW1").await;
        shell(&e, &format!("Clear-MobileDevice {} -AccountOnly -Confirm:$false", id("NEW1"))).await.unwrap();
        assert_eq!(shell(&e, &format!("Clear-MobileDevice {} -Confirm:$false", id("NEW1"))).await.unwrap_err(), "Regular Remote Wipe is not allowed when AccountOnly remote Wipe is pending.");
        assert_eq!(field(&stat(&e, "NEW1").await, "Status"), "AccountOnlyDeviceWipePending");
        let r = at(&e, "16.1", "Provision", "NEW1", Some(&Element::new(pr::PROVISION)), None).await.xml();
        assert_eq!(r.children.iter().map(|c| c.tag).collect::<Vec<_>>(), [pr::STATUS, pr::ACCOUNT_ONLY_REMOTE_WIPE]);
        // The plain wipe is not what was requested.
        assert_eq!(at(&e, "16.1", "Provision", "NEW1", Some(&wipe_ack(pr::REMOTE_WIPE, 1)), None).await.xml().text_of(pr::STATUS), Some("2"));
        let r = at(&e, "16.1", "Provision", "NEW1", Some(&wipe_ack(pr::ACCOUNT_ONLY_REMOTE_WIPE, 1)), None).await.xml();
        assert_eq!(r.text_of(pr::STATUS), Some("1"));
        let s = stat(&e, "NEW1").await;
        assert_eq!((field(&s, "Status").as_str(), field(&s, "DeviceWipeAckTime").as_str()), ("AccountOnlyDeviceWipeSucceeded", ""));
        assert!(!field(&s, "AccountOnlyDeviceWipeAckTime").is_empty());
    }

    #[tokio::test]
    async fn statistics_record_syncs_and_unprovisioned_devices_cannot_be_wiped_blindly() {
        let e = env().await;
        // A device that never provisioned and speaks 12.1 is "blocked", not wiped.
        assert_eq!(at(&e, "12.1", "FolderSync", "LEGACY", Some(&foldersync("0")), None).await.xml().text_of(fh::STATUS), Some("1"));
        let s = stat(&e, "LEGACY").await;
        assert_eq!((field(&s, "IsRemoteWipeSupported").as_str(), field(&s, "LastSuccessSync").as_str()), ("False", ""));
        shell(&e, "Clear-MobileDevice bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}LEGACY -Confirm:$false").await.unwrap();
        assert_eq!(field(&stat(&e, "LEGACY").await, "Status"), "DeviceBlocked");
        // A Sync stamps the attempt and the success.
        let _ = provisioned(&e, "14.1", "SYNCED").await;
        let r = at(&e, "14.1", "Sync", "SYNCED", Some(&sync_req(vec![])), None).await;
        let _ = r;
        let s = stat(&e, "SYNCED").await;
        assert!(!field(&s, "LastSyncAttemptTime").is_empty(), "{s}");
    }

    /// `shell`, but through a database handle that shares nothing with the server: the CLI is another process.
    async fn cli(e: &Env, line: &str) -> Result<(String, String), String> {
        let env = shell::Env {
            hostname: "mail.example.com".into(),
            domains: vec!["example.com".into()],
            hash_password: Box::new(|p| p.to_owned()),
            nt_hash: Box::new(|_| [0; 16]),
            data_dir: e._dir.path().to_path_buf(),
            devices: Some(Arc::new(ex_eas::EasDevices::new_isolated(e._dir.path().to_path_buf()))),
            inbox_rules: None,
            dkim: None,
            certificates: None,
        };
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        shell::run(&e.store, &env, &args, &mut out, &mut err).await.map_err(|x| x.0)?;
        Ok((String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()))
    }

    /// The device opens a Ping on its Inbox and waits; returns the running request.
    async fn waiting_ping(e: &Env, device: &str, key: &str) -> tokio::task::JoinHandle<Resp> {
        let r = at(e, "14.1", "FolderSync", device, Some(&foldersync("0")), Some(key)).await.xml();
        let inbox = folder_map(&r)["Inbox"].clone();
        let ping = Element::new(pg::PING)
            .with(t(pg::HEARTBEAT_INTERVAL, 600))
            .with(Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, &inbox)).with(t(pg::CLASS, "Email"))));
        let app = e.app.clone();
        let req = Env::post_req("bob@example.com", "Ping", "14.1", device, Some(&ping));
        let h = tokio::spawn(async move {
            let r = app.oneshot(req).await.unwrap();
            let (parts, body) = r.into_parts();
            Resp { status: parts.status, headers: parts.headers, body: axum::body::to_bytes(body, 1 << 20).await.unwrap().to_vec() }
        });
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(!h.is_finished(), "the ping must wait");
        h
    }

    #[tokio::test]
    async fn a_wipe_ordered_from_the_cli_releases_the_waiting_ping() {
        let e = env().await;
        let key = provisioned(&e, "14.1", "WIPE3").await;
        let id = "bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}WIPE3";
        let h = waiting_ping(&e, "WIPE3", &key).await;
        let started = std::time::Instant::now();
        cli(&e, &format!("Clear-MobileDevice {id} -Confirm:$false")).await.unwrap();
        let r = tokio::time::timeout(std::time::Duration::from_secs(10), h).await.expect("the ping was not released").unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(8), "{:?}", started.elapsed());
        assert_eq!(r.xml().text_of(pg::STATUS), Some("7"));
        // The device does a FolderSync, is told to provision, and Provision hands out the wipe.
        assert_eq!(at(&e, "14.1", "FolderSync", "WIPE3", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("140"));
        assert!(at(&e, "14.1", "Provision", "WIPE3", Some(&Element::new(pr::PROVISION)), None).await.xml().has(pr::REMOTE_WIPE));
    }

    #[tokio::test]
    async fn a_removal_ordered_from_the_cli_releases_the_waiting_ping() {
        let e = env().await;
        let key = provisioned(&e, "14.1", "WIPE4").await;
        let id = "bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}WIPE4";
        let h = waiting_ping(&e, "WIPE4", &key).await;
        cli(&e, &format!("Remove-MobileDevice {id} -Confirm:$false")).await.unwrap();
        let r = tokio::time::timeout(std::time::Duration::from_secs(10), h).await.expect("the ping was not released").unwrap();
        assert_eq!(r.xml().text_of(pg::STATUS), Some("7"));
        // The partnership is gone: the device has to provision again.
        assert_eq!(at(&e, "14.1", "FolderSync", "WIPE4", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("142"));
    }

    #[tokio::test]
    async fn a_failed_order_leaves_the_ping_waiting() {
        let e = env().await;
        let key = provisioned(&e, "14.1", "WIPE5").await;
        let h = waiting_ping(&e, "WIPE5", &key).await;
        // An order that fails (no such device in that mailbox) changes nothing a Ping hears of.
        cli(&e, "Clear-MobileDevice alice@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}WIPE5 -Confirm:$false").await.unwrap_err();
        tokio::time::sleep(std::time::Duration::from_millis(3500)).await;
        assert!(!h.is_finished(), "the ping must keep waiting");
        h.abort();
    }

    // The cmdlet run inside the server wakes the Ping at once, without waiting for the counter poll.
    #[tokio::test]
    async fn a_wipe_ordered_in_the_server_process_releases_the_waiting_ping_at_once() {
        let e = env().await;
        let key = provisioned(&e, "14.1", "WIPE6").await;
        let id = "bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}WIPE6";
        let h = waiting_ping(&e, "WIPE6", &key).await;
        shell(&e, &format!("Clear-MobileDevice {id} -Confirm:$false")).await.unwrap();
        let r = tokio::time::timeout(std::time::Duration::from_secs(2), h).await.expect("the ping was not released at once").unwrap();
        assert_eq!(r.xml().text_of(pg::STATUS), Some("7"));
    }
    // ---- the requestor of a wipe, device access control, the mailbox log

    /// `EXMAIL_SHELL_USER` is process-wide: the tests that set it take turns.
    static SHELL_USER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn set_shell_user(who: Option<&str>) {
        // SAFETY: only the tests of this module touch it, and they hold SHELL_USER.
        unsafe {
            match who {
                Some(w) => std::env::set_var("EXMAIL_SHELL_USER", w),
                None => std::env::remove_var("EXMAIL_SHELL_USER"),
            }
        }
    }

    // The executing user's primary SMTP address is the requestor.
    #[tokio::test]
    async fn clear_mobile_device_records_the_requestor() {
        let _g = SHELL_USER.lock().await;
        let e = env().await;
        let _ = provisioned(&e, "14.1", "REQ1").await;
        let _ = provisioned(&e, "14.1", "REQ2").await;
        set_shell_user(Some("alice"));
        shell(&e, "Clear-MobileDevice bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}REQ1 -Confirm:$false").await.unwrap();
        set_shell_user(None);
        shell(&e, "Clear-MobileDevice bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}REQ2 -Confirm:$false").await.unwrap();
        assert_eq!(field(&stat(&e, "REQ1").await, "LastDeviceWipeRequestor"), "alice@example.com");
        assert_eq!(field(&stat(&e, "REQ2").await, "LastDeviceWipeRequestor"), "");
    }

    /// `shell` for arguments that hold spaces.
    async fn shell_args(e: &Env, args: &[&str]) -> Result<(String, String), String> {
        let env = shell::Env {
            hostname: "mail.example.com".into(),
            domains: vec!["example.com".into()],
            hash_password: Box::new(|p| p.to_owned()),
            nt_hash: Box::new(|_| [0; 16]),
            data_dir: e._dir.path().to_path_buf(),
            devices: Some(Arc::new(ex_eas::EasDevices::new(e._dir.path().to_path_buf()))),
            inbox_rules: None,
            dkim: None,
            certificates: None,
        };
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        shell::run(&e.store, &env, &args, &mut out, &mut err).await.map_err(|x| x.0)?;
        Ok((String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()))
    }

    fn throttle(r: &Resp) -> Option<String> {
        r.headers.get("x-ms-asthrottle").map(|v| v.to_str().unwrap().to_owned())
    }

    // The individual lists first, then the rules, then the default level;
    // Command.HandleBlockedState - HTTP 403 / DeviceIsBlockedForThisUser (129) and X-MS-ASThrottle: <reason>.
    #[tokio::test]
    async fn individual_device_lists_allow_and_block() {
        let e = env().await;
        let key = provisioned(&e, "14.1", "ACC1").await;
        let s = stat(&e, "ACC1").await;
        assert_eq!((field(&s, "DeviceAccessState").as_str(), field(&s, "DeviceAccessStateReason").as_str()), ("Allowed", "Global"));
        shell(&e, "Set-CASMailbox bob@example.com -ActiveSyncBlockedDeviceIDs ACC1").await.unwrap();
        let (cas, _) = shell(&e, "Get-CASMailbox bob@example.com --fl").await.unwrap_or_default();
        assert!(cas.is_empty() || cas.contains("ACC1"), "{cas}");
        let r = at(&e, "14.1", "FolderSync", "ACC1", Some(&foldersync("0")), Some(&key)).await;
        assert_eq!(r.xml().text_of(fh::STATUS), Some("129"));
        assert_eq!(throttle(&r).as_deref(), Some("Individual"));
        // before 14.0 the status is not in the body
        let r = at(&e, "12.1", "FolderSync", "ACC1", Some(&foldersync("0")), None).await;
        assert_eq!((r.status.as_u16(), throttle(&r).as_deref()), (403, Some("Individual")));
        let s = stat(&e, "ACC1").await;
        assert_eq!((field(&s, "DeviceAccessState").as_str(), field(&s, "DeviceAccessStateReason").as_str()), ("Blocked", "Individual"));
        // another device of the mailbox is not touched
        let k2 = provisioned(&e, "14.1", "ACC2").await;
        assert_eq!(at(&e, "14.1", "FolderSync", "ACC2", Some(&foldersync("0")), Some(&k2)).await.xml().text_of(fh::STATUS), Some("1"));
        // removed from the list, the device syncs again; the allow list wins over a rule
        shell(&e, "Set-CASMailbox bob@example.com -ActiveSyncBlockedDeviceIDs $null").await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "ACC1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("1"));
        shell(&e, "New-ActiveSyncDeviceAccessRule -QueryString iPhone -Characteristic DeviceType -AccessLevel Block").await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "ACC1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("129"));
        shell(&e, "Set-CASMailbox bob@example.com -ActiveSyncAllowedDeviceIDs ACC1").await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "ACC1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("1"));
        let s = stat(&e, "ACC1").await;
        assert_eq!((field(&s, "DeviceAccessState").as_str(), field(&s, "DeviceAccessStateReason").as_str()), ("Allowed", "Individual"));
    }

    #[tokio::test]
    async fn device_access_rules_and_the_default_access_level() {
        let e = env().await;
        let key = provisioned(&e, "14.1", "RULE1").await;
        let (o, _) = shell(&e, "New-ActiveSyncDeviceAccessRule -QueryString IPHONE -Characteristic DeviceModel -AccessLevel Block").await.unwrap();
        assert!(o.contains("IPHONE (DeviceModel)"), "{o}");
        assert!(shell(&e, "New-ActiveSyncDeviceAccessRule -QueryString IPHONE -Characteristic DeviceModel -AccessLevel Allow").await.unwrap_err().contains("already exists"));
        // the model of the device is "iPhone" (Provision's DeviceInformation)
        let r = at(&e, "14.1", "FolderSync", "RULE1", Some(&foldersync("0")), Some(&key)).await;
        assert_eq!((r.xml().text_of(fh::STATUS), throttle(&r).as_deref()), (Some("129"), Some("DeviceRule")));
        let s = stat(&e, "RULE1").await;
        assert_eq!(field(&s, "DeviceAccessState"), "Blocked");
        assert_eq!(field(&s, "DeviceAccessControlRule"), "IPHONE (DeviceModel)");
        // a UserAgent rule is looked at before the model
        shell(&e, "New-ActiveSyncDeviceAccessRule -QueryString TestAgent/1.0 -Characteristic UserAgent -AccessLevel Allow").await.unwrap();
        let mut req = Env::post_req("bob@example.com", "FolderSync", "14.1", "RULE1", Some(&foldersync("0")));
        req.headers_mut().insert("X-MS-PolicyKey", key.parse().unwrap());
        req.headers_mut().insert("User-Agent", "testagent/1.0".parse().unwrap());
        assert_eq!(e.send(req).await.xml().text_of(fh::STATUS), Some("1"));
        let (list, _) = shell(&e, "Get-ActiveSyncDeviceAccessRule").await.unwrap();
        assert!(list.contains("IPHONE (DeviceModel)") && list.contains("TestAgent/1.0 (UserAgent)"), "{list}");
        shell_args(&e, &["Set-ActiveSyncDeviceAccessRule", "iphone (devicemodel)", "-AccessLevel", "Allow"]).await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "RULE1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("1"));
        assert!(shell_args(&e, &["Remove-ActiveSyncDeviceAccessRule", "nope (UserAgent)", "-Confirm:$false"]).await.unwrap_err().contains("couldn't be found"));
        shell_args(&e, &["Remove-ActiveSyncDeviceAccessRule", "TestAgent/1.0 (UserAgent)", "-Confirm:$false"]).await.unwrap();
        // the default access level: a device no rule names
        shell_args(&e, &["Remove-ActiveSyncDeviceAccessRule", "IPHONE (DeviceModel)", "-Confirm:$false"]).await.unwrap();
        let (rules, _) = shell(&e, "Get-ActiveSyncDeviceAccessRule").await.unwrap();
        assert!(!rules.contains("IPHONE"), "{rules}");
        shell(&e, "Set-ActiveSyncOrganizationSettings -DefaultAccessLevel Block").await.unwrap();
        let (org, _) = shell(&e, "Get-ActiveSyncOrganizationSettings").await.unwrap();
        assert!(org.contains("DefaultAccessLevel") && org.contains("Block"), "{org}");
        let r = at(&e, "14.1", "FolderSync", "RULE2", Some(&foldersync("0")), None).await;
        assert_eq!((r.xml().text_of(fh::STATUS), throttle(&r).as_deref()), (Some("129"), Some("Global")));
        assert_eq!(field(&stat(&e, "RULE2").await, "DeviceAccessState"), "Blocked");
        shell(&e, "Set-ActiveSyncOrganizationSettings -DefaultAccessLevel Allow").await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "RULE2", Some(&foldersync("0")), None).await.xml().text_of(fh::STATUS), Some("1"));
    }

    // A quarantined device gets no server changes and refusals
    // from the commands that cannot run.
    #[tokio::test]
    async fn a_quarantined_device_sees_no_mail() {
        let e = env().await;
        let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
        e.store.append_message(e.bob, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
        async fn adds(e: &Env, device: &str) -> usize {
            let r = at(e, "14.1", "FolderSync", device, Some(&foldersync("0")), None).await.xml();
            let cid = folder_map(&r)["Inbox"].clone();
            let r = at(e, "14.1", "Sync", device, Some(&sync_req(vec![coll(0, &cid, vec![])])), None).await.xml();
            let k = key_of(first_coll(&r));
            let r = at(e, "14.1", "Sync", device, Some(&sync_req(vec![coll(&k, &cid, vec![t(a::GET_CHANGES, 1), body_opts()])])), None).await.xml();
            first_coll(&r).find(a::COMMANDS).map_or(0, |c| c.find_all(a::ADD).count())
        }
        assert_eq!(adds(&e, "Q1").await, 1);
        shell(&e, "Set-ActiveSyncOrganizationSettings -DefaultAccessLevel Quarantine").await.unwrap();
        assert_eq!(adds(&e, "Q2").await, 0);
        // a new partnership is in the device discovery period (14 minutes) until it has sent its device information
        let s = stat(&e, "Q2").await;
        assert_eq!((field(&s, "DeviceAccessState").as_str(), field(&s, "DeviceAccessStateReason").as_str()), ("DeviceDiscovery", "Global"));
        // FolderCreate cannot run (Sync_ClientServerConversion)
        let req = Element::new(fh::FOLDER_CREATE).with(t(fh::SYNC_KEY, "1")).with(t(fh::PARENT_ID, "0")).with(t(fh::DISPLAY_NAME, "X")).with(t(fh::TYPE, 12));
        assert_eq!(at(&e, "14.1", "FolderCreate", "Q2", Some(&req), None).await.xml().text_of(fh::STATUS), Some("6"));
        // back to Allow: the same device sees its mail
        shell(&e, "Set-ActiveSyncOrganizationSettings -DefaultAccessLevel Allow").await.unwrap();
        assert_eq!(adds(&e, "Q3").await, 1);
    }

    #[tokio::test]
    async fn a_quarantined_device_cannot_use_the_ids_it_knows() {
        let e = env().await;
        let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
        let mail = e.store.append_message(e.bob, inbox.id, MSG_ATT, Flags::default(), &[], None).await.unwrap();
        let contacts = e.store.folder_by_role(e.bob, FolderRole::Contacts).await.unwrap();
        let key = provisioned(&e, "14.1", "QK1").await;
        let r = at(&e, "14.1", "FolderSync", "QK1", Some(&foldersync("0")), Some(&key)).await.xml();
        let (cid, con) = (folder_map(&r)["Inbox"].clone(), folder_map(&r)["Contacts"].clone());
        let sync = |c: Element| { let (e, key) = (&e, key.clone()); async move { at(e, "14.1", "Sync", "QK1", Some(&sync_req(vec![c])), Some(&key)).await.xml() } };
        let k = key_of(first_coll(&sync(coll(0, &cid, vec![])).await));
        let r = sync(coll(&k, &cid, vec![t(a::GET_CHANGES, 1), body_opts()])).await;
        let k = key_of(first_coll(&r));
        let sid = first_coll(&r).find(a::COMMANDS).unwrap().find(a::ADD).unwrap().text_of(a::SERVER_ID).unwrap().to_owned();
        let file = format!("{sid}:0").replace(':', "%3a");
        let con_key = key_of(first_coll(&sync(coll(0, &con, vec![])).await));
        let ops = |op: Element| { let (e, key) = (&e, key.clone()); async move { at(e, "14.1", "ItemOperations", "QK1", Some(&Element::new(io::ITEM_OPERATIONS).with(op)), Some(&key)).await.xml() } };
        let answer = |r: &Element| { let op = &r.find(io::RESPONSE).unwrap().children[0]; (op.text_of(io::STATUS).unwrap().to_owned(), op.has(io::PROPERTIES)) };
        let fetch = |kids: Vec<Element>| Element::new(io::FETCH).with(t(io::STORE, "Mailbox")).with_all(kids);
        let item = || fetch(vec![t(a::COLLECTION_ID, &cid), t(a::SERVER_ID, &sid)]);
        let att = || fetch(vec![t(ab::FILE_REFERENCE, &file)]);
        let empty = || Element::new(io::EMPTY_FOLDER_CONTENTS).with(t(a::COLLECTION_ID, &cid));
        let oof = Element::new(se::SETTINGS).with(Element::new(se::OOF).with(Element::new(se::GET).with(t(se::BODY_TYPE, "Text"))));
        // allowed: both fetches work
        assert_eq!(answer(&ops(item()).await), ("1".into(), true));
        assert_eq!(answer(&ops(att()).await), ("1".into(), true));

        shell(&e, "Set-ActiveSyncOrganizationSettings -DefaultAccessLevel Quarantine").await.unwrap();
        assert_eq!(answer(&ops(item()).await), ("3".into(), false));
        assert_eq!(answer(&ops(att()).await), ("3".into(), false));
        assert_eq!(answer(&ops(empty()).await).0, "3");
        let mv = Element::new(io::MOVE).with(Element::opaque(io::CONVERSATION_ID, vec![7; 16])).with(t(io::DST_FLD_ID, &con));
        assert_eq!(answer(&ops(mv).await).0, "3");
        // an item that does not exist is still told apart, as in the original
        assert_eq!(answer(&ops(fetch(vec![t(a::COLLECTION_ID, &cid), t(a::SERVER_ID, format!("{cid}:999"))])).await).0, "6");
        let r = at(&e, "14.1", "Settings", "QK1", Some(&oof), Some(&key)).await.xml();
        assert_eq!((r.find(se::OOF).unwrap().text_of(se::STATUS), r.find(se::OOF).unwrap().has(se::GET)), (Some("7"), false));

        let cmds = Element::new(a::COMMANDS)
            .with(Element::new(a::CHANGE).with(t(a::SERVER_ID, &sid)).with(Element::new(a::APPLICATION_DATA).with(t(em::READ, 1))))
            .with(Element::new(a::FETCH).with(t(a::SERVER_ID, &sid)))
            .with(Element::new(a::DELETE).with(t(a::SERVER_ID, &sid)));
        let r = sync(coll(&k, &cid, vec![t(a::GET_CHANGES, 0), cmds])).await;
        let got: Vec<_> = first_coll(&r).find(a::RESPONSES).unwrap().children.iter().map(|c| (c.tag, c.text_of(a::SERVER_ID).unwrap().to_owned(), c.text_of(a::STATUS).unwrap().to_owned(), c.has(a::APPLICATION_DATA))).collect();
        assert_eq!(got, [(a::CHANGE, sid.clone(), "6".to_owned(), false), (a::FETCH, sid.clone(), "9".to_owned(), false), (a::DELETE, sid.clone(), "6".to_owned(), false)]);
        let add = Element::new(a::ADD).with(t(a::CLIENT_ID, "c1")).with(Element::new(a::APPLICATION_DATA).with(t(co::FILE_AS, "X")));
        let r = sync(coll(&con_key, &con, vec![t(a::GET_CHANGES, 0), Element::new(a::COMMANDS).with(add)])).await;
        let add = first_coll(&r).find(a::RESPONSES).unwrap().find(a::ADD).unwrap().clone();
        assert_eq!((add.text_of(a::CLIENT_ID), add.text_of(a::STATUS), add.has(a::SERVER_ID)), (Some("c1"), Some("6"), false));
        // nothing happened to the mailbox
        let now = e.store.item(e.bob, mail.id).await.unwrap();
        assert!(now.folder_id == inbox.id && !now.flags.contains(Flags::SEEN));
        assert!(e.store.items(e.bob, contacts.id).await.unwrap().is_empty());

        // allowed again: the same ids work
        shell(&e, "Set-ActiveSyncOrganizationSettings -DefaultAccessLevel Allow").await.unwrap();
        assert_eq!(answer(&ops(item()).await), ("1".into(), true));
    }

    // A device that becomes Quarantined
    // gets the user mail in its Inbox and the administrators get the admin mail; a Blocked device gets the user mail only; the
    // state not changing sends nothing again.
    #[tokio::test]
    async fn a_quarantined_device_mails_the_user_and_the_administrators_once() {
        let dir = std::path::Path::new("/srv/exchange/exchange-install/V15/ClientAccess/ecp");
        let Some(subject) = ex_core::managed_resources::airsync_string(dir, "en-US", "Strings", "RESTQuarantinedMailSubject", &[]) else { return };
        let blocked_subject = ex_core::managed_resources::airsync_string(dir, "en-US", "Strings", "RESTAccessBlockedMailSubject", &[]).unwrap();
        let e = env().await;
        let carol = e.store.create_account("carol@example.com", "Carol", None).await.unwrap().id;
        let key = provisioned(&e, "14.1", "ABQ1").await;
        let count = |who: i64, s: String| {
            let e = &e;
            async move { folder_subjects(e, who, FolderRole::Inbox).await.into_iter().filter(|(_, x)| *x == s).count() }
        };
        let admin_subject = ex_core::managed_resources::airsync_string(dir, "en-US", "EASServerStrings", "AdminMailSubject", &["Bob", "bob"]).unwrap();
        shell_args(&e, &["Set-ActiveSyncOrganizationSettings", "-DefaultAccessLevel", "Quarantine", "-AdminMailRecipients", "alice@example.com,carol@example.com", "-UserMailInsert", "Call IT"]).await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "ABQ1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("1"));
        assert_eq!(field(&stat(&e, "ABQ1").await, "DeviceAccessState"), "Quarantined");
        assert_eq!(count(e.bob, subject.clone()).await, 1);
        let user_mail = e.store.items(e.bob, e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap().id).await.unwrap();
        assert!(!user_mail[0].flags.contains(ex_store::Flags::SEEN));
        let raw = e.store.item_content(&user_mail[0]).await.unwrap();
        let html = mail_parser::MessageParser::default().parse(&raw).unwrap().body_html(0).unwrap().into_owned();
        assert!(html.contains("<p>Call IT</p>") && html.contains("iPhone"), "{html}");
        for who in [e.alice, carol] {
            assert_eq!(count(who, admin_subject.clone()).await, 1, "admin mail");
        }
        // the same state again: nothing more
        at(&e, "14.1", "FolderSync", "ABQ1", Some(&foldersync("0")), Some(&key)).await;
        assert_eq!(count(e.bob, subject.clone()).await, 1);
        assert_eq!(count(e.alice, admin_subject.clone()).await, 1);
        // blocked: the user mail only
        shell(&e, "Set-CASMailbox bob@example.com -ActiveSyncBlockedDeviceIDs ABQ1").await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "ABQ1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("129"));
        assert_eq!(count(e.bob, blocked_subject.clone()).await, 1);
        assert_eq!(count(e.alice, admin_subject.clone()).await, 1);
        at(&e, "14.1", "FolderSync", "ABQ1", Some(&foldersync("0")), Some(&key)).await;
        assert_eq!(count(e.bob, blocked_subject).await, 1);
    }

    // The log is kept while ActiveSyncDebugLogging is on, the
    // Authorization header is masked, and the logs are mailed to the executing user and the given addresses.
    #[tokio::test]
    async fn the_mailbox_log_is_kept_and_mailed_without_credentials() {
        let _g = SHELL_USER.lock().await;
        let e = env().await;
        let key = provisioned(&e, "14.1", "LOG1").await;
        let id = "bob@example.com\\ExchangeActiveSyncDevices\\iPhone\u{a7}LOG1";
        // no logging, no log
        set_shell_user(None);
        let err = shell(&e, "Get-MobileDeviceStatistics -Mailbox bob@example.com -GetMailboxLog").await.unwrap_err();
        assert!(err.starts_with("Logs couldn't be retrieved for your mobile device."), "{err}");
        shell(&e, "Set-CASMailbox bob@example.com -ActiveSyncDebugLogging $true").await.unwrap();
        assert_eq!(at(&e, "14.1", "FolderSync", "LOG1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("1"));
        // no address to mail them to (no executing user): the logs exist but nothing is sent
        let err = shell(&e, &format!("Get-MobileDeviceStatistics {id} -GetMailboxLog")).await.unwrap_err();
        assert_eq!(err, "The Exchange ActiveSync Mailbox Log failed to send email.");
        set_shell_user(Some("alice"));
        let (o, _) = shell_mail(&e, &format!("Get-MobileDeviceStatistics {id} -GetMailboxLog")).await.unwrap();
        set_shell_user(None);
        assert!(o.contains("RequestHeader") && o.contains("Log Entry: 0"), "{o}");
        assert!(o.contains("Authorization: ********"), "{o}");
        assert!(!o.contains("Ym9iQGV4YW1wbGUuY29t") && !o.contains("secret"), "the report holds a credential: {o}");
        let inbox = folder_subjects(&e, e.alice, FolderRole::Inbox).await;
        assert!(inbox.iter().any(|(_, s)| s == "Exchange ActiveSync Mailbox Logs - bob"), "{inbox:?}");
        // the log stops with the switch
        shell(&e, "Set-CASMailbox bob@example.com -ActiveSyncDebugLogging $false").await.unwrap();
        let before = o.matches("Log Entry:").count();
        assert_eq!(at(&e, "14.1", "FolderSync", "LOG1", Some(&foldersync("0")), Some(&key)).await.xml().text_of(fh::STATUS), Some("1"));
        set_shell_user(Some("alice"));
        let (o, _) = shell_mail(&e, &format!("Get-MobileDeviceStatistics {id} -GetMailboxLog")).await.unwrap();
        set_shell_user(None);
        assert_eq!(o.matches("Log Entry:").count(), before, "{o}");
    }

    /// `shell` with the mail system of the server (the log mail is submitted through it).
    async fn shell_mail(e: &Env, line: &str) -> Result<(String, String), String> {
        let config = Config {
            hostname: "mail.example.com".into(),
            domains: vec!["example.com".into()],
            data_dir: e._dir.path().to_path_buf(),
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
        let state = AppState { config: Arc::new(config), store: e.store.clone(), tls: None };
        let env = shell::Env {
            hostname: "mail.example.com".into(),
            domains: vec!["example.com".into()],
            hash_password: Box::new(|p| p.to_owned()),
            nt_hash: Box::new(|_| [0; 16]),
            data_dir: e._dir.path().to_path_buf(),
            devices: Some(Arc::new(ex_eas::EasDevices::new(e._dir.path().to_path_buf()).with_state(state))),
            inbox_rules: None,
            dkim: None,
            certificates: None,
        };
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        shell::run(&e.store, &env, &args, &mut out, &mut err).await.map_err(|x| x.0)?;
        Ok((String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap()))
    }

}

#[tokio::test]
async fn oof_set_clamps_the_external_audience_for_internal_only_mailboxes() {
    use se::{APPLIES_TO_EXTERNAL_KNOWN as K, APPLIES_TO_EXTERNAL_UNKNOWN as U};
    let e = env().await;
    let st = |v: i32| t(se::OOF_STATE, v);
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(K, 1, Some("ext"), Some("HTML")), oof_msg(U, 1, Some("ext"), Some("HTML"))]).await, "1");
    assert_eq!(ex_pim::Oof::load(&e.store, e.bob).await.unwrap().external_audience, ex_pim::Audience::All);
    let env = ex_directory::shell::Env {
        hostname: "mail.example.com".into(),
        domains: vec!["example.com".into()],
        hash_password: Box::new(ex_auth::hash_password),
        nt_hash: Box::new(ex_auth::nt_hash),
        data_dir: std::env::temp_dir(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = ["Set-Mailbox", "bob@example.com", "-ExternalOofOptions", "InternalOnly"].iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    ex_directory::shell::run(&e.store, &env, &args, &mut out, &mut err).await.unwrap();
    assert!(err.is_empty());
    assert_eq!(oof_set_status(&e, vec![st(1), oof_msg(K, 1, Some("ext"), Some("HTML")), oof_msg(U, 1, Some("ext"), Some("HTML"))]).await, "1");
    assert_eq!(ex_pim::Oof::load(&e.store, e.bob).await.unwrap().external_audience, ex_pim::Audience::None);
}

/// New devices of two mailboxes start up at the same time (FolderSync, Sync to the first data, Ping), the write-heavy
/// moment of ActiveSync: every device allocates short folder ids and item ids in `eas.db` together with the others.
/// None of the requests may fail (HTTP 500 from `database is locked`). Bounded: 8 devices x 3 rounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_device_startup_never_gets_a_database_error() {
    let e = env().await;
    for id in [e.bob, e.alice] {
        let inbox = e.store.folder_by_role(id, FolderRole::Inbox).await.unwrap();
        for _ in 0..6 {
            e.store.append_message(id, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
        }
    }
    for round in 0..3 {
        let mut tasks = Vec::new();
        for n in 0..8 {
            let app = e.app.clone();
            let store = e.store.clone();
            let (user, account) = if n % 2 == 0 { ("bob@example.com", e.bob) } else { ("alice@example.com", e.alice) };
            let device = format!("CONC{round}x{n}");
            tasks.push(tokio::spawn(async move {
                let send = |cmd: &str, body: Element| {
                    let (app, req, what) = (app.clone(), Env::post_req(user, cmd, "14.1", &device, Some(&body)), format!("{cmd} {user} {device}"));
                    async move {
                        let r = app.oneshot(req).await.unwrap();
                        let (parts, body) = r.into_parts();
                        let body = axum::body::to_bytes(body, 1 << 26).await.unwrap().to_vec();
                        assert_eq!(parts.status, StatusCode::OK, "{what}: {}", String::from_utf8_lossy(&body));
                        decode(&body).unwrap_or_else(|er| panic!("{what}: bad wbxml {er}"))
                    }
                };
                let r = send("FolderSync", foldersync("0")).await;
                assert_eq!(r.text_of(fh::STATUS), Some("1"));
                let inbox_id = folder_map(&r)["Inbox"].clone();
                let r = send("Sync", sync_req(vec![coll(0, &inbox_id, vec![body_opts()])])).await;
                let key = key_of(first_coll(&r));
                let r = send("Sync", sync_req(vec![coll(&key, &inbox_id, vec![t(a::GET_CHANGES, 1), body_opts()])])).await;
                assert_eq!(first_coll(&r).text_of(a::STATUS), Some("1"));
                assert!(first_coll(&r).find(a::COMMANDS).unwrap().find_all(a::ADD).count() >= 6);
                // New mail makes the Ping answer at once (status 2, changes available).
                let inbox = store.folder_by_role(account, FolderRole::Inbox).await.unwrap();
                store.append_message(account, inbox.id, MSG, Flags::default(), &[], None).await.unwrap();
                let ping = Element::new(pg::PING)
                    .with(t(pg::HEARTBEAT_INTERVAL, 60))
                    .with(Element::new(pg::FOLDERS).with(Element::new(pg::FOLDER).with(t(pg::ID, &inbox_id)).with(t(pg::CLASS, "Email"))));
                let r = send("Ping", ping).await;
                assert_eq!(r.text_of(pg::STATUS), Some("2"));
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
    }
}

/// A moderator's vote from an ActiveSync client. Exchange's AirSync has no voting code of its own (no `VotingInfo`, no verb
/// response): `SendMail` converts the client's MIME like any inbound message (`InboundMimeConverter.PromoteTnef` promotes the
/// MAPI properties of a `winmail.dat` part), and the arbitration mailbox's `DecisionHandler` reads `PidLidVerbResponse` and
/// `PidTagReportTag` from the result. A plain "Approve" reply is no decision (no subject or body fallback).
#[tokio::test]
async fn a_moderator_votes_with_sendmail_and_a_tnef_part() {
    use base64::Engine;
    let e = env().await;
    let hash = ex_auth::hash_password("secret");
    e.store.create_account("dave@example.com", "Dave", Some(&hash)).await.unwrap();
    let shell = ex_directory::shell::Env {
        hostname: "mail.example.com".into(),
        domains: vec!["example.com".into()],
        hash_password: Box::new(|p| format!("hash:{p}")),
        nt_hash: Box::new(|p| [p.len() as u8; 16]),
        data_dir: e.state.config.data_dir.clone(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = ["Set-Mailbox", "dave", "-ModerationEnabled", "$true", "-ModeratedBy", "bob@example.com"].iter().map(|s| s.to_string()).collect();
    ex_directory::shell::run(&e.store, &shell, &args, &mut Vec::new(), &mut Vec::new()).await.unwrap();
    let alice = e.store.account(e.alice).await.unwrap();
    for subject in ["First", "Second", "Third"] {
        let raw = format!("From: alice@example.com\r\nTo: dave@example.com\r\nSubject: {subject}\r\nMessage-ID: <{subject}@a.test>\r\n\r\nbody\r\n");
        ex_smtp::submit(&e.state, &alice, raw.as_bytes(), &[]).await.unwrap();
    }
    let dave = e.store.account_by_address("dave@example.com").await.unwrap().unwrap();
    let dave_inbox = e.store.folder_by_role(dave.id, FolderRole::Inbox).await.unwrap();
    assert!(e.store.items(dave.id, dave_inbox.id).await.unwrap().is_empty(), "held");
    let bob_inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    assert_eq!(e.store.items(e.bob, bob_inbox.id).await.unwrap().len(), 3, "three approval requests reached the moderator");

    let arb = ex_smtp::moderation::arbitration_address(&e.state);
    let tag_of = |s: &str| ex_smtp::moderation::load_all(&e.state).into_iter().find(|p| p.subject.contains(s)).unwrap().correlation;
    let vote = |client: &str, response: &str, tag: &[u8]| {
        let tnef = base64::engine::general_purpose::STANDARD.encode(ex_smtp::encode_tnef_vote(response, tag));
        let mime = format!("From: bob@example.com\r\nTo: {arb}\r\nSubject: {response}: Approval requested:x\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\n\r\n--b\r\nContent-Type: application/ms-tnef; name=\"winmail.dat\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{tnef}\r\n--b--\r\n");
        send_mail(client, &mime, false)
    };
    // Approve: the message is delivered to dave.
    let r = e.cmd("SendMail", &vote("v1", "Approve", &tag_of("First"))).await;
    assert!(r.body.is_empty(), "{:?}", String::from_utf8_lossy(&r.body));
    let got = e.store.items(dave.id, dave_inbox.id).await.unwrap();
    assert_eq!(got.iter().map(|i| i.subject.as_str()).collect::<Vec<_>>(), ["First"]);
    // Reject: not delivered, the sender is told.
    assert!(e.cmd("SendMail", &vote("v2", "Reject", &tag_of("Second"))).await.body.is_empty());
    assert_eq!(e.store.items(dave.id, dave_inbox.id).await.unwrap().len(), 1);
    let alice_inbox = e.store.folder_by_role(e.alice, FolderRole::Inbox).await.unwrap();
    let notices: Vec<_> = e.store.items(e.alice, alice_inbox.id).await.unwrap().into_iter().filter(|i| i.item_class == "IPM.Note.Microsoft.Approval.Reply.Reject").collect();
    assert_eq!(notices.len(), 1);
    // The words alone decide nothing.
    let plain = format!("From: bob@example.com\r\nTo: {arb}\r\nSubject: Approve\r\n\r\nApprove\r\n");
    let r = e.cmd("SendMail", &send_mail("v3", &plain, false)).await;
    assert_eq!(e.store.items(dave.id, dave_inbox.id).await.unwrap().len(), 1, "no TNEF, no vote: {:?}", String::from_utf8_lossy(&r.body));
    assert!(ex_smtp::moderation::load_all(&e.state).iter().any(|p| p.subject.contains("Third") && !p.done), "Third is still undecided");
}

// ---------------------------------------------------------------------- mobile device mailbox policies

mod mobile_policy {
    use super::*;
    use ex_directory::shell;

    async fn shell(e: &Env, line: &str) -> Result<String, String> {
        let env = shell::Env {
            hostname: "mail.example.com".into(),
            domains: vec!["example.com".into()],
            hash_password: Box::new(|p| p.to_owned()),
            nt_hash: Box::new(|_| [0; 16]),
            data_dir: e._dir.path().to_path_buf(),
            devices: Some(Arc::new(ex_eas::EasDevices::new(e._dir.path().to_path_buf()))),
            inbox_rules: None,
            dkim: None,
            certificates: None,
        };
        let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        shell::run(&e.store, &env, &args, &mut out, &mut err).await.map_err(|x| x.0)?;
        Ok(String::from_utf8(out).unwrap())
    }

    async fn at(e: &Env, user: &str, version: &str, cmd: &str, device: &str, body: Option<&Element>, key: Option<&str>) -> Resp {
        let mut req = Env::post_req(user, cmd, version, device, body);
        if let Some(k) = key {
            req.headers_mut().insert("X-MS-PolicyKey", k.parse().unwrap());
        }
        e.send(req).await
    }

    /// Phase one; DeviceInformation is a protocol error before 14.1.
    fn phase_one(version: &str) -> Element {
        let mut p = Element::new(pr::PROVISION);
        if version >= "14.1" {
            p.push(Element::new(se::DEVICE_INFORMATION).with(Element::new(se::SET).with(t(se::MODEL, "iPhone"))));
        }
        p.with(Element::new(pr::POLICIES).with(Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML"))))
    }

    fn ack(key: &str, status: u32) -> Element {
        Element::new(pr::PROVISION).with(Element::new(pr::POLICIES).with(
            Element::new(pr::POLICY).with(t(pr::POLICY_TYPE, "MS-EAS-Provisioning-WBXML")).with(t(pr::POLICY_KEY, key)).with(t(pr::STATUS, status)),
        ))
    }

    /// The `eas-provisioningdoc` phase one hands out, and the key to acknowledge.
    async fn doc(e: &Env, user: &str, version: &str, device: &str) -> (Element, String) {
        let r = at(e, user, version, "Provision", device, Some(&phase_one(version)), None).await.xml();
        let p = r.path(&[pr::POLICIES, pr::POLICY]).unwrap_or_else(|| panic!("no policy in {r:?}"));
        (p.find(pr::DATA).unwrap().find(pr::EAS_PROVISIONINGDOC).unwrap().clone(), p.text_of(pr::POLICY_KEY).unwrap().to_owned())
    }

    /// Provisions and returns the key the device holds.
    async fn provision(e: &Env, user: &str, version: &str, device: &str) -> String {
        let (_, key) = doc(e, user, version, device).await;
        let r = at(e, user, version, "Provision", device, Some(&ack(&key, 1)), None).await.xml();
        r.path(&[pr::POLICIES, pr::POLICY]).unwrap().text_of(pr::POLICY_KEY).unwrap().to_owned()
    }

    /// What a FolderSync with the key gets: the EAS status, or the HTTP status of a bare error.
    async fn sync_status(e: &Env, user: &str, version: &str, device: &str, key: Option<&str>) -> String {
        let r = at(e, user, version, "FolderSync", device, Some(&foldersync("0")), key).await;
        if r.body.is_empty() { r.status.as_u16().to_string() } else { r.xml().text_of(fh::STATUS).unwrap_or("-").to_owned() }
    }

    #[tokio::test]
    async fn the_provisioning_document_comes_from_the_policy_of_the_mailbox() {
        let e = env().await;
        shell(&e, "New-MobileDeviceMailboxPolicy -Name Strict -PasswordEnabled $true -MinPasswordLength 6 -MaxPasswordFailedAttempts 8 -MaxInactivityTimeLock 00:10:00 -PasswordExpiration 30.00:00:00 -PasswordHistory 3 -MaxAttachmentSize 5000 -AllowCamera $false -AllowBluetooth HandsfreeOnly -MaxEmailAgeFilter OneWeek -MaxCalendarAgeFilter OneMonth -MaxEmailBodyTruncationSize 512 -AllowNonProvisionableDevices $true -UnapprovedInROMApplicationList badapp -ApprovedApplicationList 0123456789abcdef0123456789abcdef01234567:good.exe").await.unwrap();
        shell(&e, "Set-CASMailbox bob@example.com -ActiveSyncMailboxPolicy Strict").await.unwrap();
        let (d, key) = doc(&e, "bob@example.com", "14.1", "P1").await;
        assert_ne!(key, "0");
        let v = |tag| d.text_of(tag).map(str::to_owned);
        assert_eq!(v(pr::DEVICE_PASSWORD_ENABLED).as_deref(), Some("1"));
        assert_eq!(v(pr::MIN_DEVICE_PASSWORD_LENGTH).as_deref(), Some("6"));
        assert_eq!(v(pr::MAX_DEVICE_PASSWORD_FAILED_ATTEMPTS).as_deref(), Some("8"));
        assert_eq!(v(pr::MAX_INACTIVITY_TIME_DEVICE_LOCK).as_deref(), Some("600"));
        assert_eq!(v(pr::DEVICE_PASSWORD_EXPIRATION).as_deref(), Some("30"));
        assert_eq!(v(pr::DEVICE_PASSWORD_HISTORY).as_deref(), Some("3"));
        assert_eq!(v(pr::MAX_ATTACHMENT_SIZE).as_deref(), Some("5000"));
        assert_eq!(v(pr::ALLOW_CAMERA).as_deref(), Some("0"));
        assert_eq!(v(pr::ALLOW_BLUETOOTH).as_deref(), Some("1"));
        assert_eq!(v(pr::MAX_EMAIL_AGE_FILTER).as_deref(), Some("3"));
        assert_eq!(v(pr::MAX_CALENDAR_AGE_FILTER).as_deref(), Some("5"));
        assert_eq!(v(pr::MAX_EMAIL_BODY_TRUNCATION_SIZE).as_deref(), Some("512"));
        assert_eq!(d.find(pr::UNAPPROVED_IN_ROM_APPLICATION_LIST).unwrap().text_of(pr::APPLICATION_NAME), Some("badapp"));
        // The hash is sent in Base64 (HexStringConverter.GetBytes, Convert.ToBase64String).
        assert_eq!(d.find(pr::APPROVED_APPLICATION_LIST).unwrap().text_of(pr::HASH), Some("ASNFZ4mrze8BI0VniavN7wEjRWc="));
        // A 12.0 device has no 12.1 attributes.
        let (d12, _) = doc(&e, "bob@example.com", "12.0", "P12").await;
        assert!(d12.find(pr::ALLOW_CAMERA).is_none() && d12.text_of(pr::DEVICE_PASSWORD_ENABLED) == Some("1"));
        // The statistics name the policy the device was handed.
        let stats = shell(&e, "Get-MobileDeviceStatistics -Mailbox bob@example.com").await.unwrap();
        assert!(stats.lines().any(|l| l.starts_with("DevicePolicyApplied") && l.ends_with("Strict")), "{stats}");
        // The policy applies to this mailbox only: Alice gets the default policy.
        let (a, _) = doc(&e, "alice@example.com", "14.1", "P1").await;
        assert_eq!(a.text_of(pr::DEVICE_PASSWORD_ENABLED), Some("0"));
        assert_eq!(a.text_of(pr::ALLOW_CAMERA), Some("1"));
        assert!(a.find(pr::MIN_DEVICE_PASSWORD_LENGTH).unwrap().text.is_none());
        // A device of Bob's is not the one Alice had: the devices of one mailbox share the policy.
        let (b2, _) = doc(&e, "bob@example.com", "14.1", "P2").await;
        assert_eq!(b2.text_of(pr::MIN_DEVICE_PASSWORD_LENGTH), Some("6"));
    }

    /// The 14.1 document of a policy as the lab Exchange SE hands it out (same policy created there with the same
    /// cmdlet; tag order, empty elements and wire values), tags in document order as `Name=text` (`>` opens a list).
    const LAB_DOC: &str = "DevicePasswordEnabled=1\n\
AlphanumericDevicePasswordRequired=0\n\
PasswordRecoveryEnabled=0\n\
RequireStorageCardEncryption=0\n\
AttachmentsEnabled=1\n\
MinDevicePasswordLength=6\n\
MaxInactivityTimeDeviceLock=600\n\
MaxDevicePasswordFailedAttempts=8\n\
MaxAttachmentSize=\n\
AllowSimpleDevicePassword=1\n\
DevicePasswordExpiration=\n\
DevicePasswordHistory=0\n\
AllowStorageCard=1\n\
AllowCamera=0\n\
RequireDeviceEncryption=0\n\
AllowUnsignedApplications=1\n\
AllowUnsignedInstallationPackages=1\n\
MinDevicePasswordComplexCharacters=1\n\
AllowWiFi=1\n\
AllowTextMessaging=1\n\
AllowPOPIMAPEmail=1\n\
AllowBluetooth=1\n\
AllowIrDA=1\n\
RequireManualSyncWhenRoaming=0\n\
AllowDesktopSync=1\n\
MaxCalendarAgeFilter=0\n\
AllowHTMLEmail=1\n\
MaxEmailAgeFilter=3\n\
MaxEmailBodyTruncationSize=-1\n\
MaxEmailHTMLBodyTruncationSize=-1\n\
RequireSignedSMIMEMessages=0\n\
RequireEncryptedSMIMEMessages=0\n\
RequireSignedSMIMEAlgorithm=0\n\
RequireEncryptionSMIMEAlgorithm=0\n\
AllowSMIMEEncryptionAlgorithmNegotiation=2\n\
AllowSMIMESoftCerts=1\n\
AllowBrowser=1\n\
AllowConsumerEmail=1\n\
AllowRemoteDesktop=1\n\
AllowInternetSharing=1\n\
UnapprovedInROMApplicationList=>\n\
ApplicationName=badapp\n\
ApprovedApplicationList=>\n\
Hash=ASNFZ4mrze8BI0VniavN7wEjRWc=\n\
";

    fn flatten(e: &Element, out: &mut Vec<String>) {
        for c in &e.children {
            if c.children.is_empty() {
                out.push(format!("{}={}", c.tag.name().unwrap_or("?"), c.text.clone().unwrap_or_default()));
            } else {
                out.push(format!("{}=>", c.tag.name().unwrap_or("?")));
                flatten(c, out);
            }
        }
    }

    #[tokio::test]
    async fn the_document_equals_the_one_of_the_lab() {
        let e = env().await;
        shell(&e, "New-MobileDeviceMailboxPolicy -Name Strict -AllowNonProvisionableDevices $false -PasswordEnabled $true -MinPasswordLength 6 -MaxPasswordFailedAttempts 8 -MaxInactivityTimeLock 00:10:00 -AllowCamera $false -AllowBluetooth HandsfreeOnly -MaxEmailAgeFilter OneWeek -UnapprovedInROMApplicationList badapp -ApprovedApplicationList 0123456789abcdef0123456789abcdef01234567:good.exe").await.unwrap();
        shell(&e, "Set-CASMailbox bob@example.com -ActiveSyncMailboxPolicy Strict").await.unwrap();
        let (d, _) = doc(&e, "bob@example.com", "14.1", "G1").await;
        let mut got = Vec::new();
        flatten(&d, &mut got);
        assert_eq!(got.join("\n") + "\n", LAB_DOC);
    }

    #[tokio::test]
    async fn a_changed_policy_makes_the_device_provision_again() {
        let e = env().await;
        let key = provision(&e, "bob@example.com", "14.1", "C1").await;
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "C1", Some(&key)).await, "1");
        // Settings that are not in the document do not touch the key.
        shell(&e, "Set-MobileDeviceMailboxPolicy Default -DevicePolicyRefreshInterval 10:00:00 -AllowExternalDeviceManagement $true").await.unwrap();
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "C1", Some(&key)).await, "1");
        // A setting of the document: the key the device holds is not the one needed (InvalidPolicyKey).
        shell(&e, "Set-MobileDeviceMailboxPolicy Default -PasswordEnabled $true -MinPasswordLength 4").await.unwrap();
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "C1", Some(&key)).await, "144");
        // Without a key the default policy still serves (AllowNonProvisionableDevices).
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "C1", None).await, "1");
        let (d, new_key) = doc(&e, "bob@example.com", "14.1", "C1").await;
        assert_eq!(d.text_of(pr::MIN_DEVICE_PASSWORD_LENGTH), Some("4"));
        assert_ne!(new_key, key);
        let r = at(&e, "bob@example.com", "14.1", "Provision", "C1", Some(&ack(&new_key, 1)), None).await.xml();
        let held = r.path(&[pr::POLICIES, pr::POLICY]).unwrap().text_of(pr::POLICY_KEY).unwrap().to_owned();
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "C1", Some(&held)).await, "1");
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "C1", Some(&key)).await, "144");
        // A 12.0 device only sees the settings of the pre-12.1 document: AllowCamera is not one of them.
        let k12 = provision(&e, "bob@example.com", "12.0", "C12").await;
        shell(&e, "Set-MobileDeviceMailboxPolicy Default -AllowCamera $false").await.unwrap();
        assert_eq!(sync_status(&e, "bob@example.com", "12.0", "C12", Some(&k12)).await, "1");
        // The policy interval: after it the device must provision (PolicyRefresh).
        shell(&e, "Set-MobileDeviceMailboxPolicy Default -DevicePolicyRefreshInterval 00:00:01").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2200)).await;
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "C1", Some(&held)).await, "143");
    }

    #[tokio::test]
    async fn a_strict_policy_refuses_devices_that_do_not_provision() {
        let e = env().await;
        shell(&e, "Set-MobileDeviceMailboxPolicy Default -AllowNonProvisionableDevices $false").await.unwrap();
        // No key at all: LegacyDeviceOnStrictPolicy (the first request of a device is told to provision).
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "S1", None).await, "141");
        // A key it was never given: DeviceNotProvisioned.
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "S2", Some("999")).await, "142");
        // Provision works and then so do the commands.
        let key = provision(&e, "bob@example.com", "14.1", "S3").await;
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "S3", Some(&key)).await, "1");
        // Partial success of the device (status 2) is refused with DeviceNotFullyProvisionable; "policy ignored" (3)
        // gets no key; the external management status (4) needs AllowExternalDeviceManagement.
        let (_, k) = doc(&e, "bob@example.com", "14.1", "S4").await;
        let r = at(&e, "bob@example.com", "14.1", "Provision", "S4", Some(&ack(&k, 2)), None).await;
        assert!(r.body.is_empty() || r.xml().text_of(pr::STATUS) == Some("139"), "{:?}", r.status);
        let r = at(&e, "bob@example.com", "14.1", "Provision", "S4", Some(&ack(&k, 4)), None).await;
        assert!(r.body.is_empty() || r.xml().text_of(pr::STATUS) == Some("145"), "{:?}", r.status);
        let r = at(&e, "bob@example.com", "14.1", "Provision", "S4", Some(&ack(&k, 3)), None).await.xml();
        assert_eq!(r.path(&[pr::POLICIES, pr::POLICY, pr::STATUS]).and_then(|s| s.as_str()), Some("1"));
        assert!(r.path(&[pr::POLICIES, pr::POLICY, pr::POLICY_KEY]).is_none());
        // A 12.0 device cannot take a policy that needs a 12.1 setting when non-provisionable devices are refused.
        shell(&e, "Set-MobileDeviceMailboxPolicy Default -AllowCamera $false").await.unwrap();
        let r = at(&e, "bob@example.com", "12.0", "Provision", "S5", Some(&phase_one("12.0")), None).await;
        assert!(r.body.is_empty() || r.xml().text_of(pr::STATUS) == Some("139"), "{:?}", r.status);
        // Before 14.0 the status is only the HTTP one.
        assert_eq!(sync_status(&e, "bob@example.com", "12.0", "S5", None).await, "403");
        // Another mailbox with a permissive policy is served.
        shell(&e, "New-MobileDeviceMailboxPolicy -Name Loose -AllowNonProvisionableDevices $true").await.unwrap();
        shell(&e, "Set-CASMailbox alice@example.com -ActiveSyncMailboxPolicy Loose").await.unwrap();
        assert_eq!(sync_status(&e, "alice@example.com", "14.1", "S1", None).await, "1");
        // No default policy and nothing assigned: no policy applies, no key is needed.
        shell(&e, "Remove-MobileDeviceMailboxPolicy Default").await.unwrap();
        assert_eq!(sync_status(&e, "bob@example.com", "14.1", "S6", None).await, "1");
    }
}

/// Lab (2026-12-24): a delivered `From: a, b` message syncs with the first address alone as `Email:From`.
#[tokio::test]
async fn sync_gives_one_from_address() {
    let e = env().await;
    let inbox_id = folder_ids(&e).await["Inbox"].clone();
    let inbox = e.store.folder_by_role(e.bob, FolderRole::Inbox).await.unwrap();
    let raw = b"From: a@example.net,\r\n b@example.net\r\nTo: bob@example.com\r\nSubject: two\r\n\r\nx\r\n";
    e.store.append_message(e.bob, inbox.id, raw, Flags::default(), &[], None).await.unwrap();
    let (_, r) = prime(&e, &inbox_id, vec![body_opts()]).await;
    let adds: Vec<&Element> = r.find(a::COMMANDS).unwrap().find_all(a::ADD).collect();
    assert_eq!(adds[0].find(a::APPLICATION_DATA).unwrap().text_of(em::FROM), Some("a@example.net"));
}

/// A message sent without SaveInSentItems is kept in Recoverable Items\Purges of a held mailbox.
#[tokio::test]
async fn a_hold_keeps_a_sent_message_without_a_copy() {
    let e = env().await;
    e.store.set_attr(e.bob, ex_store::quota::attrs::LITIGATION_HOLD, "true", ex_store::Source::Local).await.unwrap();
    let mime = "To: alice@example.com\r\nSubject: Held\r\n\r\nbody\r\n";
    assert!(e.cmd("SendMail", &send_mail("c1", mime, false)).await.body.is_empty());
    let kept = e.store.dumpster_items(e.bob, ex_store::DumpsterFolder::Purges).await.unwrap();
    assert_eq!(kept.iter().map(|i| i.item.subject.as_str()).collect::<Vec<_>>(), ["Held"]);
}
