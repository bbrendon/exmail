//! HTTP-level tests: real MAPI/HTTP requests through `handle` against a temp-dir store.

use crate::{
    aux,
    ext::{self, Encoding, RopBuffer},
    handle, http,
    ids::StoreId,
    nspi::{self, Stat},
    props::{Cell, PropTag, PropValue, Style, ec, read_row, tags, write_tag_array32},
    rop::{INVALID_HANDLE, ROP_LOGON},
    wire::{Reader, Writer},
};
use axum::{body::Body, extract::Request, http::StatusCode};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use std::sync::Arc;

pub(crate) const PW: &str = "secret";

pub(crate) struct Env {
    pub(crate) state: AppState,
    pub(crate) _dir: tempfile::TempDir,
}

pub(crate) async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::from_toml(&format!(
        "hostname = \"mail.example.test\"\ndomains = [\"example.test\"]\ndata_dir = {:?}\n",
        dir.path()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password(PW);
    store.create_account("alice@example.test", "Alice Example", Some(&hash)).await.unwrap();
    store.create_account("bob@example.test", "Bob", Some(&hash)).await.unwrap();
    Env { state: AppState { config: Arc::new(config), store, tls: None }, _dir: dir }
}

pub(crate) fn basic(user: &str, pw: &str) -> String {
    format!("Basic {}", B64.encode(format!("{user}:{pw}")))
}

pub(crate) struct Resp {
    pub(crate) status: StatusCode,
    pub(crate) headers: axum::http::HeaderMap,
    pub(crate) body: Vec<u8>,
}

impl Resp {
    pub(crate) fn header(&self, n: &str) -> String {
        self.headers.get(n).map(|v| v.to_str().unwrap().to_owned()).unwrap_or_default()
    }

    pub(crate) fn code(&self) -> u32 {
        self.header("x-responsecode").parse().unwrap_or(u32::MAX)
    }

    /// Cookies from Set-Cookie as (name, value).
    pub(crate) fn cookies(&self) -> Vec<(String, String)> {
        self.headers
            .get_all("set-cookie")
            .iter()
            .map(|v| {
                let first = v.to_str().unwrap().split(';').next().unwrap();
                let (n, val) = first.split_once('=').unwrap();
                (n.to_owned(), val.to_owned())
            })
            .collect()
    }

    pub(crate) fn cookie(&self, name: &str) -> String {
        self.cookies().into_iter().find(|(n, _)| n == name).map(|(_, v)| v).unwrap_or_default()
    }

    /// The text of the meta-tags and closing headers, and the body after the blank line.
    pub(crate) fn split(&self) -> (String, &[u8]) {
        let i = self.body.windows(4).position(|w| w == b"\r\n\r\n").expect("no blank line after meta-tags") + 4;
        (String::from_utf8(self.body[..i].to_vec()).unwrap(), &self.body[i..])
    }
}

pub(crate) async fn send(e: &Env, method: &str, path: &str, auth: Option<&str>, headers: &[(&str, &str)], body: Vec<u8>) -> Resp {
    let mut b = Request::builder().method(method).uri(path);
    if let Some(a) = auth {
        b = b.header("authorization", a);
    }
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = handle(e.state.clone(), b.body(Body::from(body)).unwrap()).await;
    let (parts, body) = resp.into_parts();
    let bytes = axum::body::to_bytes(body, 64 << 20).await.unwrap();
    Resp { status: parts.status, headers: parts.headers, body: bytes.to_vec() }
}

/// An authenticated MAPI/HTTP POST.
pub(crate) async fn mapi(e: &Env, user: &str, path: &str, rtype: &str, cookies: &[(&str, &str)], body: Vec<u8>) -> Resp {
    let cookie = cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
    let auth = basic(user, PW);
    let mut hs = vec![
        ("content-type", "application/mapi-http"),
        ("x-requesttype", rtype),
        ("x-requestid", "{11111111-2222-3333-4444-555555555555}:1"),
        ("x-clientinfo", "{AAAAAAAA-0000-0000-0000-000000000001}:7"),
        ("x-clientapplication", "Outlook/16.0.17000.20000"),
    ];
    if !cookie.is_empty() {
        hs.push(("cookie", &cookie));
    }
    send(e, "POST", path, Some(&auth), &hs, body).await
}

pub(crate) const EMSMDB: &str = "/mapi/emsmdb";
pub(crate) const NSPI: &str = "/mapi/nspi";

pub(crate) fn connect_body(dn: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.cstr(dn).u32(0).u32(1252).u32(0x409).u32(0x409).u32(0);
    w.into_vec()
}

pub(crate) fn logon_rop() -> Vec<u8> {
    let mut w = Writer::new();
    w.u8(ROP_LOGON).u8(0).u8(0).u8(1).u32(0x0100_0000).u32(0).u16(0);
    w.into_vec()
}

pub(crate) fn execute_body(rops: Vec<u8>, handles: Vec<u32>, flags: u32, enc: Encoding) -> Vec<u8> {
    let buf = RopBuffer { rops, handles }.encode();
    let chain = ext::build_chain(&[buf], enc).unwrap();
    let mut w = Writer::new();
    w.u32(flags).u32(chain.len() as u32).bytes(&chain).u32(0x10000).u32(0);
    w.into_vec()
}

/// Connects as `user`; returns the context and sequence cookies.
pub(crate) async fn connect(e: &Env, user: &str) -> (String, String) {
    let r = mapi(e, user, EMSMDB, "Connect", &[], connect_body("")).await;
    assert_eq!(r.code(), 0);
    (r.cookie("MapiContext"), r.cookie("MapiSequence"))
}

#[tokio::test]
async fn connect_execute_logon_disconnect() {
    let e = env().await;

    // Connect.
    let r = mapi(&e, "alice@example.test", EMSMDB, "Connect", &[], connect_body("")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.header("content-type"), "application/mapi-http");
    assert_eq!(r.header("x-requesttype"), "Connect");
    assert_eq!(r.header("x-requestid"), "{11111111-2222-3333-4444-555555555555}:1");
    assert_eq!(r.header("x-clientinfo"), "{AAAAAAAA-0000-0000-0000-000000000001}:7");
    assert_eq!(r.header("x-serverapplication"), "Exchange/15.02.2562.057");
    assert_eq!(r.header("x-pendingperiod"), "15000");
    assert_eq!(r.header("x-expirationinfo"), "900000");
    assert_eq!(r.header("content-length"), r.body.len().to_string());
    assert_eq!(r.code(), 0);
    // Cookies with an expiry.
    let set: Vec<String> = r.headers.get_all("set-cookie").iter().map(|v| v.to_str().unwrap().to_owned()).collect();
    assert_eq!(set.len(), 3);
    for name in ["MapiContext=", "MapiSequence=", "sid="] {
        let c = set.iter().find(|c| c.starts_with(name)).unwrap_or_else(|| panic!("no {name} cookie"));
        assert!(c.contains("Expires=") && c.contains("HttpOnly"), "{c}");
    }
    // Framing and body.
    let (meta, body) = r.split();
    assert!(meta.starts_with("PROCESSING\r\nDONE\r\nX-ResponseCode: 0\r\nX-ElapsedTime: "), "{meta}");
    assert!(meta.contains("\r\nX-StartTime: ") && meta.ends_with("GMT\r\n\r\n"), "{meta}");
    let mut b = Reader::new(body);
    assert_eq!((b.u32().unwrap(), b.u32().unwrap()), (0, 0));
    let (_polls, retry, _delay) = (b.u32().unwrap(), b.u32().unwrap(), b.u32().unwrap());
    assert_eq!(retry, 6);
    assert_eq!(b.cstr().unwrap(), b"", "DnPrefix: empty, as Exchange's RpcDispatch.Connect");
    assert_eq!(b.utf16z().unwrap(), "Alice Example");
    // Auxiliary buffer: the blocks RpcDispatch.Connect writes (MapiEndpoint, ServerCapabilities, EndpointCapabilities,
    // ExOrgInfo, ServerSessionInfo with the ConnectionID, ClientControl).
    let n = b.u32().unwrap() as usize;
    let blocks = crate::aux::parse(b.bytes(n).unwrap()).unwrap();
    assert!(b.is_empty());
    assert_eq!(blocks.iter().map(|x| x.block_type).collect::<Vec<_>>(), [67, 70, 72, 23, 75, 10]);
    let u: Vec<u16> = blocks[4].data[2..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let info = String::from_utf16(&u[..u.len() - 1]).unwrap();
    assert!(info.starts_with("ClientAccessServer=") && info.contains(",ConnectTime=") && info.contains(",ConnectionID="), "{info}");

    let ctx = r.cookie("MapiContext");
    let seq1 = r.cookie("MapiSequence");
    assert!(!ctx.is_empty() && !seq1.is_empty());

    // Execute(RopLogon), request obfuscated and compressed where it helps.
    let body = execute_body(logon_rop(), vec![INVALID_HANDLE], 0, Encoding { compress_min: Some(1), xor: true });
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", &ctx), ("MapiSequence", &seq1)], body).await;
    assert_eq!(r.code(), 0);
    assert_eq!(r.header("x-requesttype"), "Execute");
    assert!(r.headers.get("content-length").is_none(), "Execute streams");
    let seq2 = r.cookie("MapiSequence");
    assert_ne!(seq2, seq1);
    assert_eq!(r.cookie("MapiContext"), ctx);
    let (meta, body) = r.split();
    assert!(meta.starts_with("PROCESSING\r\nDONE\r\nX-ResponseCode: 0\r\n"), "{meta}");
    let mut b = Reader::new(body);
    assert_eq!((b.u32().unwrap(), b.u32().unwrap(), b.u32().unwrap()), (0, 0, 0));
    let n = b.u32().unwrap() as usize;
    let chain = b.bytes(n).unwrap();
    assert_eq!(b.u32().unwrap(), 0);
    assert!(b.is_empty());
    let payload = ext::parse_chain(chain).unwrap().concat();
    let rb = RopBuffer::parse(&payload).unwrap();
    assert_eq!(rb.handles.len(), 1);
    assert_ne!(rb.handles[0], INVALID_HANDLE);
    let mut rr = Reader::new(&rb.rops);
    assert_eq!((rr.u8().unwrap(), rr.u8().unwrap(), rr.u32().unwrap()), (ROP_LOGON, 0, 0));
    assert_eq!(rr.u8().unwrap(), 1);
    let root = StoreId::read(&mut rr).unwrap();
    assert_eq!(root.replid, 1);

    // Re-using the old sequence cookie is a sequencing violation (15), the new one works.
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", &ctx), ("MapiSequence", &seq1)], execute_body(vec![], vec![], 0, Encoding::PLAIN)).await;
    assert_eq!((r.status, r.code()), (StatusCode::OK, 15));
    assert!(r.body.is_empty());

    // Disconnect, then the context is gone.
    let mut d = Writer::new();
    d.u32(0);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Disconnect", &[("MapiContext", &ctx), ("MapiSequence", &seq2)], d.into_vec()).await;
    assert_eq!(r.code(), 0);
    let (_, body) = r.split();
    assert_eq!(body, &[0u8; 12]);
    assert!(r.headers.get_all("set-cookie").iter().all(|c| c.to_str().unwrap().contains("Max-Age=0")));
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", &ctx), ("MapiSequence", &seq2)], execute_body(vec![], vec![], 0, Encoding::PLAIN)).await;
    assert_eq!(r.code(), 10);
}

#[tokio::test]
async fn sessions_are_bound_to_the_user_and_endpoint() {
    let e = env().await;
    let (ctx, seq) = connect(&e, "alice@example.test").await;
    let exec = || execute_body(vec![], vec![], 0, Encoding::PLAIN);
    // Bob cannot use Alice's cookies.
    let r = mapi(&e, "bob@example.test", EMSMDB, "Execute", &[("MapiContext", &ctx), ("MapiSequence", &seq)], exec()).await;
    assert_eq!(r.code(), 10);
    // Neither can the NSPI endpoint.
    let r = mapi(&e, "alice@example.test", NSPI, "GetProps", &[("MapiContext", &ctx), ("MapiSequence", &seq)], vec![]).await;
    assert_eq!(r.code(), 10);
    // Missing cookies.
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[], exec()).await;
    assert_eq!(r.code(), 13);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", &ctx)], exec()).await;
    assert_eq!(r.code(), 13);
    // Unknown context.
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", "nope"), ("MapiSequence", &seq)], exec()).await;
    assert_eq!(r.code(), 10);
    // Alice still works.
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", &ctx), ("MapiSequence", &seq)], exec()).await;
    assert_eq!(r.code(), 0);
}

#[tokio::test]
async fn authentication_and_request_validation() {
    let e = env().await;
    // No credentials, wrong password: 401 with a challenge.
    let r = send(&e, "POST", EMSMDB, None, &[("x-requesttype", "PING"), ("x-requestid", "1")], vec![]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert!(r.headers.get_all("www-authenticate").iter().any(|v| v.to_str().unwrap().starts_with("Basic")));
    assert_eq!(r.headers.get_all("www-authenticate").iter().count(), 3, "Negotiate, NTLM, Basic");
    let bad = basic("alice@example.test", "wrong");
    let r = send(&e, "POST", EMSMDB, Some(&bad), &[("x-requesttype", "PING"), ("x-requestid", "1")], vec![]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let r = send(&e, "GET", EMSMDB, None, &[], vec![]).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);

    let a = basic("alice@example.test", PW);
    // Missing X-RequestType / X-RequestId: 7.
    let r = send(&e, "POST", EMSMDB, Some(&a), &[("x-requestid", "1")], vec![]).await;
    assert_eq!((r.status, r.code()), (StatusCode::OK, 7));
    let r = send(&e, "POST", EMSMDB, Some(&a), &[("x-requesttype", "PING")], vec![]).await;
    assert_eq!((r.status, r.code()), (StatusCode::OK, 7));
    // Unknown request type, and a request type of the other endpoint: 5.
    let r = mapi(&e, "alice@example.test", EMSMDB, "Frobnicate", &[], vec![]).await;
    assert_eq!((r.status, r.code()), (StatusCode::OK, 5));
    assert_eq!(r.header("x-requesttype"), "Frobnicate");
    let r = mapi(&e, "alice@example.test", EMSMDB, "Bind", &[], vec![]).await;
    assert_eq!(r.code(), 5);
    let r = mapi(&e, "alice@example.test", NSPI, "Connect", &[], vec![]).await;
    assert_eq!(r.code(), 5);
    // Unknown path and verb.
    let r = send(&e, "POST", "/mapi/other", Some(&a), &[("x-requesttype", "PING"), ("x-requestid", "1")], vec![]).await;
    assert_eq!((r.status, r.code()), (StatusCode::NOT_FOUND, 3));
    let r = send(&e, "PUT", EMSMDB, Some(&a), &[], vec![]).await;
    assert_eq!(r.code(), 2);
    // Malformed bodies: 12. Oversized: 9.
    let r = mapi(&e, "alice@example.test", EMSMDB, "Connect", &[], b"no terminator".to_vec()).await;
    assert_eq!(r.code(), 12);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Connect", &[], connect_body("")[..12].to_vec()).await;
    assert_eq!(r.code(), 12);
    let mut lying = connect_body("");
    let n = lying.len();
    lying[n - 4..].copy_from_slice(&0x7FFF_FFFFu32.to_le_bytes());
    let r = mapi(&e, "alice@example.test", EMSMDB, "Connect", &[], lying).await;
    assert_eq!(r.code(), 12);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Dummy", &[], vec![0; http::MAX_BODY + 1]).await;
    assert_eq!(r.code(), 9);
    // Connecting for somebody else's DN fails inside the body with a nonzero ErrorCode and creates no session.
    let r = mapi(&e, "alice@example.test", EMSMDB, "Connect", &[], connect_body("/o=First Organization/ou=Other/cn=Recipients/cn=nobody")).await;
    assert_eq!(r.code(), 0);
    assert!(r.cookies().is_empty());
    let (_, body) = r.split();
    assert_eq!(u32::from_le_bytes(body[4..8].try_into().unwrap()), ec::UNKNOWN_USER);
}

#[tokio::test]
async fn execute_with_garbage_rop_buffers_reports_rpc_format() {
    let e = env().await;
    let (ctx, seq) = connect(&e, "alice@example.test").await;
    let mut w = Writer::new();
    w.u32(0).u32(5).bytes(&[1, 2, 3, 4, 5]).u32(0x10000).u32(0);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", &ctx), ("MapiSequence", &seq)], w.into_vec()).await;
    assert_eq!(r.code(), 0);
    let (_, body) = r.split();
    assert_eq!(u32::from_le_bytes(body[4..8].try_into().unwrap()), ec::RPC_FORMAT);
    // The session survived and its (rotated) sequence cookie works.
    let seq = r.cookie("MapiSequence");
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", &ctx), ("MapiSequence", &seq)], execute_body(vec![], vec![], 0, Encoding::PLAIN)).await;
    assert_eq!(r.code(), 0);
}

#[tokio::test]
async fn ping_dummy_get_and_notification_wait() {
    let e = env().await;
    let r = mapi(&e, "alice@example.test", EMSMDB, "PING", &[], vec![]).await;
    assert_eq!((r.status, r.code()), (StatusCode::OK, 0));
    let (meta, body) = r.split();
    assert!(meta.starts_with("PROCESSING\r\nDONE\r\n") && body.is_empty());
    assert_eq!(r.header("x-requesttype"), "PING");
    let r = mapi(&e, "alice@example.test", NSPI, "PING", &[], vec![]).await;
    assert_eq!(r.code(), 0);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Dummy", &[], vec![]).await;
    assert_eq!(r.code(), 0);

    // GET: the diagnostic page.
    let a = basic("alice@example.test", PW);
    let r = send(&e, "GET", EMSMDB, Some(&a), &[], vec![]).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.header("content-type").starts_with("text/html"));
    let page = String::from_utf8(r.body).unwrap();
    assert!(page.contains("MAPI over HTTP") && page.contains("Exchange/15.02.2562.057") && page.contains("/mapi/emsmdb"));

    // NotificationWait holds the request, then reports no event; it sets the context cookie but no sequence cookie (as the
    // lab: an old sequence cookie applied when the wait ends would break the next Execute).
    http::set_notification_hold(std::time::Duration::from_millis(60));
    let (ctx, seq) = connect(&e, "alice@example.test").await;
    let mut w = Writer::new();
    w.u32(0).u32(0);
    let started = std::time::Instant::now();
    let r = mapi(&e, "alice@example.test", EMSMDB, "NotificationWait", &[("MapiContext", &ctx), ("MapiSequence", &seq)], w.into_vec()).await;
    assert!(started.elapsed() >= std::time::Duration::from_millis(50));
    assert_eq!(r.code(), 0);
    assert_eq!(r.cookie("MapiSequence"), "", "no sequence cookie on NotificationWait");
    assert_eq!(r.cookie("MapiContext"), ctx);
    let (meta, body) = r.split();
    assert!(meta.starts_with("PROCESSING\r\nDONE\r\n"));
    assert_eq!(body, &[0u8; 16]);
    // Without a session: 13.
    let mut w = Writer::new();
    w.u32(0).u32(0);
    let r = mapi(&e, "alice@example.test", EMSMDB, "NotificationWait", &[], w.into_vec()).await;
    assert_eq!(r.code(), 13);
}

#[tokio::test]
async fn aux_buffers_in_requests_are_accepted_and_ignored() {
    let e = env().await;
    // An auxiliary buffer with one block, wrapped in an extended buffer.
    let payload = vec![8, 0, 1, 0x05, 1, 2, 3, 4];
    let aux_buf = ext::build_chain(&[payload], Encoding::PLAIN).unwrap();
    assert_eq!(aux::parse(&aux_buf).unwrap().len(), 1);
    let mut w = Writer::new();
    w.cstr("").u32(0).u32(1252).u32(0).u32(0).u32(aux_buf.len() as u32).bytes(&aux_buf);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Connect", &[], w.into_vec()).await;
    assert_eq!(r.code(), 0);
    let (_, body) = r.split();
    assert_eq!(u32::from_le_bytes(body[4..8].try_into().unwrap()), 0);
    // Garbage auxiliary data is ignored too.
    let mut w = Writer::new();
    w.cstr("").u32(0).u32(1252).u32(0).u32(0).u32(3).bytes(&[9, 9, 9]);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Connect", &[], w.into_vec()).await;
    assert_eq!(r.code(), 0);
    assert!(!r.cookie("MapiContext").is_empty());
}

fn bind_body() -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(0).u8(0).u32(0);
    w.into_vec()
}

#[tokio::test]
async fn nspi_bind_props_resolve_urls_unbind() {
    let e = env().await;
    let u = "alice@example.test";
    let r = mapi(&e, u, NSPI, "Bind", &[], bind_body()).await;
    assert_eq!(r.code(), 0);
    let (ctx, mut seq) = (r.cookie("MapiContext"), r.cookie("MapiSequence"));
    assert!(!ctx.is_empty());
    let (_, body) = r.split();
    assert_eq!(&body[..8], &[0; 8]);
    assert_eq!(Reader::new(&body[8..24]).guid().unwrap(), nspi::server_guid("mail.example.test"));

    let mid = nspi::mid_for_account(1);
    // GetProps for our own entry.
    let want = [tags::DISPLAY_NAME, tags::SMTP_ADDRESS];
    let mut w = Writer::new();
    w.u32(0).u8(1);
    Stat { current_rec: mid, ..Default::default() }.write(&mut w);
    w.u8(1);
    write_tag_array32(&mut w, &want);
    w.u32(0);
    let r = mapi(&e, u, NSPI, "GetProps", &[("MapiContext", &ctx), ("MapiSequence", &seq)], w.into_vec()).await;
    assert_eq!(r.code(), 0);
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    let mut b = Reader::new(body);
    assert_eq!((b.u32().unwrap(), b.u32().unwrap(), b.u32().unwrap(), b.u8().unwrap()), (0, 0, 1252, 0xFF));
    assert_eq!(b.u32().unwrap(), 2);
    assert_eq!(PropValue::read_tagged(&mut b, Style::Nspi).unwrap().1, PropValue::Unicode("Alice Example".into()));

    // ResolveNames.
    let cols = [tags::DISPLAY_NAME];
    let mut w = Writer::new();
    w.u32(0).u8(0).u8(1);
    write_tag_array32(&mut w, &cols);
    w.u8(1).u32(2).utf16z("alice").utf16z("zzz").u32(0);
    let r = mapi(&e, u, NSPI, "ResolveNames", &[("MapiContext", &ctx), ("MapiSequence", &seq)], w.into_vec()).await;
    assert_eq!(r.code(), 0);
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    let mut b = Reader::new(body);
    b.skip(12).unwrap();
    assert_eq!((b.u8().unwrap(), b.u32().unwrap()), (0xFF, 2));
    assert_eq!((b.u32().unwrap(), b.u32().unwrap()), (nspi::MID_RESOLVED, nspi::MID_UNRESOLVED));
    assert_eq!(b.u8().unwrap(), 0xFF);
    b.skip(4 + 4).unwrap();
    assert_eq!(b.u32().unwrap(), 1);
    assert_eq!(read_row(&mut b, &cols, Style::Nspi).unwrap(), vec![Cell::Value(PropValue::Unicode("Alice Example".into()))]);

    // Requests the server cannot serve: ModProps is refused with an error code, the session stays usable.
    let r = mapi(&e, u, NSPI, "ModProps", &[("MapiContext", &ctx), ("MapiSequence", &seq)], vec![0; 8]).await;
    assert_eq!(r.code(), 0);
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    assert_eq!(u32::from_le_bytes(body[..4].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(body[4..8].try_into().unwrap()), ec::ACCESS_DENIED);

    // URLs need no session.
    let mut w = Writer::new();
    w.u32(0).utf16z("/o=First Organization/cn=Servers/cn=MAIL").u32(0);
    let r = mapi(&e, u, NSPI, "GetMailboxUrl", &[], w.into_vec()).await;
    assert_eq!(r.code(), 0);
    let (_, body) = r.split();
    let url = Reader::new(&body[8..]).utf16z().unwrap();
    assert!(url.starts_with("https://mail.example.test/mapi/emsmdb/?MailboxId=") && url.ends_with("@example.test"), "{url}");
    let mut w = Writer::new();
    w.u32(0).utf16z("/o=x/cn=Recipients/cn=alice").u32(0);
    let r = mapi(&e, u, NSPI, "GetAddressBookUrl", &[], w.into_vec()).await;
    let (_, body) = r.split();
    assert!(Reader::new(&body[8..]).utf16z().unwrap().starts_with("https://mail.example.test/mapi/nspi/?MailboxId="));

    // Unbind: UnbindSuccess, cookies expired, context gone.
    let mut w = Writer::new();
    w.u32(0).u32(0);
    let r = mapi(&e, u, NSPI, "Unbind", &[("MapiContext", &ctx), ("MapiSequence", &seq)], w.into_vec()).await;
    assert_eq!(r.code(), 0);
    let (_, body) = r.split();
    assert_eq!(u32::from_le_bytes(body[4..8].try_into().unwrap()), nspi::UNBIND_SUCCESS);
    let r = mapi(&e, u, NSPI, "GetProps", &[("MapiContext", &ctx), ("MapiSequence", &seq)], vec![]).await;
    assert_eq!(r.code(), 10);
}

/// Reads `StatusCode ErrorCode` and returns the error code.
fn nspi_error(body: &[u8]) -> u32 {
    assert_eq!(u32::from_le_bytes(body[..4].try_into().unwrap()), 0, "status code");
    u32::from_le_bytes(body[4..8].try_into().unwrap())
}

/// Skips an optional STAT and returns it.
fn skip_stat(b: &mut Reader<'_>) -> Option<Stat> {
    (b.u8().unwrap() != 0).then(|| Stat::read(b).unwrap())
}

fn read_rows(b: &mut Reader<'_>, style_cols: &mut Vec<PropTag>) -> Vec<Vec<Cell>> {
    if b.u8().unwrap() == 0 {
        return Vec::new();
    }
    *style_cols = crate::props::read_tag_array32(b).unwrap();
    let n = b.u32().unwrap();
    (0..n).map(|_| read_row(b, style_cols, Style::Nspi).unwrap()).collect()
}

fn text(c: &Cell) -> String {
    match c {
        Cell::Value(PropValue::Unicode(s)) => s.clone(),
        other => panic!("not a string: {other:?}"),
    }
}

/// Outlook's "Add mailbox" (Account Settings > More Settings > Advanced) resolves the typed name with an NspiGetMatches
/// whose restriction is a Property restriction RELOP_EQ on PR_ANR_W in the Nspi wire format (lab7.mitm #533). A
/// shared mailbox is found by its alias; exmail answered X-ResponseCode 12 (invalid request body) before it read the
/// Nspi form.
#[tokio::test]
async fn nspi_get_matches_finds_a_shared_mailbox_by_alias_as_outlook_asks() {
    let e = env().await;
    let shared = e.state.store.create_account_kind("engbox@example.test", "engbox", ex_store::AccountKind::Shared, None).await.unwrap();
    let u = "alice@example.test";
    let r = mapi(&e, u, NSPI, "Bind", &[], bind_body()).await;
    let (ctx, seq) = (r.cookie("MapiContext"), r.cookie("MapiSequence"));
    let mut w = Writer::new();
    // Flags, the state (container 0, total 5000, code page 1252, locales 0x409), no explicit ids, interface options.
    w.u32(0).u8(0xFF).u32(0).u32(0).u32(0).u32(0).u32(0).u32(5000).u32(1252).u32(0x409).u32(0x409);
    w.u8(0).u32(0);
    w.u8(0xFF).u8(0x04).u8(4).u32(0x360C_001F).u8(0xFF).u32(0x360C_001F).u8(0xFF).utf16z("engbox");
    w.u8(0).u32(5000).u8(0xFF).u32(1).u32(tags::DISPLAY_NAME.0).u32(0);
    let r = mapi(&e, u, NSPI, "GetMatches", &[("MapiContext", &ctx), ("MapiSequence", &seq)], w.into_vec()).await;
    assert_eq!(r.header("X-ResponseCode"), "0");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    let mut b = Reader::new(body);
    b.skip(8).unwrap();
    skip_stat(&mut b);
    assert_eq!((b.u8().unwrap(), b.u32().unwrap()), (0xFF, 1));
    assert_eq!(b.u32().unwrap(), nspi::mid_for_account(shared.id));
}

#[tokio::test]
async fn nspi_directory_lists_seeks_matches_and_resolves_all_accounts() {
    let e = env().await;
    e.state.store.create_account("carol@example.test", "Carol Danvers", None).await.unwrap();
    e.state.store.create_account("bobby@example.test", "Bobby Tables", None).await.unwrap();
    let u = "alice@example.test";
    let r = mapi(&e, u, NSPI, "Bind", &[], bind_body()).await;
    let (ctx, mut seq) = (r.cookie("MapiContext"), r.cookie("MapiSequence"));
    let call = |name: &'static str, seq: &mut String, body: Vec<u8>| {
        let (ctx, s) = (ctx.clone(), seq.clone());
        let e = &e;
        async move { mapi(e, u, NSPI, name, &[("MapiContext", &ctx), ("MapiSequence", &s)], body).await }
    };
    let cols = [tags::DISPLAY_NAME, tags::SMTP_ADDRESS];

    // The hierarchy has the one address list.
    let mut w = Writer::new();
    w.u32(4).u8(0).u8(0).u32(0);
    let r = call("GetSpecialTable", &mut seq, w.into_vec()).await;
    assert_eq!(r.code(), 0);
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    let mut b = Reader::new(body);
    assert_eq!(nspi_error(body), 0);
    b.skip(8).unwrap();
    assert_eq!(b.u32().unwrap(), 1252);
    assert_eq!(b.u8().unwrap(), 0xFF);
    assert_ne!(b.u32().unwrap(), 0, "version");
    // The default GAL, "All Address Lists" and the five default address lists below it.
    assert_eq!((b.u8().unwrap(), b.u32().unwrap()), (0xFF, 7), "container rows");
    let mut names = Vec::new();
    for _ in 0..7 {
        let n = b.u32().unwrap();
        for _ in 0..n {
            let (tag, v) = PropValue::read_tagged(&mut b, Style::Nspi).unwrap();
            if tag.id() == 0x3001 {
                names.push(v);
            }
        }
    }
    // The default GAL row carries no display name.
    assert_eq!(names[0], PropValue::Null);
    assert_eq!(names[1], PropValue::Unicode("All Address Lists".into()));

    // QueryRows pages through the list sorted by display name.
    let mut w = Writer::new();
    w.u32(0).u8(1);
    Stat { container_id: 0, ..Default::default() }.write(&mut w);
    w.u32(0).u32(3).u8(1);
    write_tag_array32(&mut w, &cols);
    w.u32(0);
    let r = call("QueryRows", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    let mut b = Reader::new(body);
    b.skip(8).unwrap();
    let st = skip_stat(&mut b).unwrap();
    assert_eq!((st.num_pos, st.total_recs), (3, 4));
    let mut c = Vec::new();
    let rows = read_rows(&mut b, &mut c);
    let first: Vec<String> = rows.iter().map(|r| text(&r[0])).collect();
    assert_eq!(first, ["Alice Example", "Bob", "Bobby Tables"]);
    // The second page continues from the returned state and ends the list.
    let mut w = Writer::new();
    w.u32(0).u8(1);
    st.write(&mut w);
    w.u32(0).u32(10).u8(1);
    write_tag_array32(&mut w, &cols);
    w.u32(0);
    let r = call("QueryRows", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    let mut b = Reader::new(body);
    b.skip(8).unwrap();
    let st2 = skip_stat(&mut b).unwrap();
    assert_eq!(st2.current_rec, nspi::MID_END_OF_TABLE);
    let rows = read_rows(&mut b, &mut c);
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0][0]), "Carol Danvers");
    assert_eq!(text(&rows[0][1]), "carol@example.test");

    // SeekEntries to "bobb" lands on Bobby Tables.
    let mut w = Writer::new();
    w.u32(0).u8(1);
    Stat::default().write(&mut w);
    w.u8(1);
    PropValue::Unicode("bobb".into()).write_tagged(&mut w, 0x3001, Style::Nspi);
    w.u8(0).u8(1);
    write_tag_array32(&mut w, &cols);
    w.u32(0);
    let r = call("SeekEntries", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    let mut b = Reader::new(body);
    b.skip(8).unwrap();
    let st = skip_stat(&mut b).unwrap();
    assert_eq!(st.current_rec, nspi::mid_for_account(4));
    let rows = read_rows(&mut b, &mut c);
    assert_eq!(text(&rows[0][0]), "Bobby Tables");

    // GetMatches with a Content restriction on the display name, in the Nspi wire format: a HasValue byte before the tagged
    // value, and one before the string.
    let mut w = Writer::new();
    w.u32(0).u8(0).u8(0).u32(0).u8(1);
    w.u8(0x03).u32(0x0001_0001).u32(tags::DISPLAY_NAME.0).u8(0xFF);
    PropValue::Unicode("bob".into()).write_tagged(&mut w, 0x3001, Style::Nspi);
    w.u8(0).u32(10).u8(1);
    write_tag_array32(&mut w, &cols);
    w.u32(0);
    let r = call("GetMatches", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    let mut b = Reader::new(body);
    b.skip(8).unwrap();
    skip_stat(&mut b);
    assert_eq!((b.u8().unwrap(), b.u32().unwrap()), (0xFF, 2));
    assert_eq!((b.u32().unwrap(), b.u32().unwrap()), (nspi::mid_for_account(2), nspi::mid_for_account(4)));
    let rows = read_rows(&mut b, &mut c);
    assert_eq!(rows.len(), 2);

    // GetMatches with the PR_ANR_W Property restriction Outlook sends (lab7.mitm #533), here wrapped in an And to
    // cover the Nspi form's 32-bit And/Or count (synthetic, not recorded); value and string each behind a HasValue byte.
    let mut w = Writer::new();
    w.u32(0).u8(0).u8(0).u32(0).u8(1);
    w.u8(0x00).u32(1);
    w.u8(0x04).u8(4).u32(0x360C_001F).u8(0xFF).u32(0x360C_001F).u8(0xFF).utf16z("carol");
    w.u8(0).u32(10).u8(1);
    write_tag_array32(&mut w, &cols);
    w.u32(0);
    let r = call("GetMatches", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    assert_eq!(r.header("X-ResponseCode"), "0");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    let mut b = Reader::new(body);
    b.skip(8).unwrap();
    skip_stat(&mut b);
    assert_eq!(b.u8().unwrap(), 0xFF);
    let n = b.u32().unwrap();
    assert_eq!(n, 1);
    assert_eq!(b.u32().unwrap(), nspi::mid_for_account(3));

    // The lab Outlook's GetMatches byte for byte (lab7.mitm #533, a bare Property restriction RELOP_EQ on PR_ANR_W
    // naming nobody) and the lab Exchange's answer: the state echoed unchanged, no ids, no columns, no rows.
    let unhex = |h: &str| (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect::<Vec<u8>>();
    let req = unhex(concat!(
        "00000000ff000000000000000000000000000000000000000088130000e404000009040000090400000000000000ff04041f000c36ff",
        "1f000c36ff650078006d00610069006c0020007200650063006f007200640069006e0067002000740065007300740020002d002000",
        "730065006e00640000000088130000ff0f0000001f0001301f00173a1f00083a1f00193a1f00183a1f00fe391f00163a1f00003a1f",
        "0002300201ff0f0300fe0f03000039030005390201f60f1e00033000000000"
    ));
    let r = call("GetMatches", &mut seq, req).await;
    seq = r.cookie("MapiSequence");
    assert_eq!(r.header("X-ResponseCode"), "0");
    let (_, body) = r.split();
    assert_eq!(
        body.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        "0000000000000000ff000000000000000000000000000000000000000088130000e40400000904000009040000ff00000000ff000000000000000000000000"
    );

    // ResolveNames: another user by address, an ambiguous prefix and an unknown name.
    let mut w = Writer::new();
    w.u32(0).u8(0).u8(1);
    write_tag_array32(&mut w, &cols);
    w.u8(1).u32(3).utf16z("carol@example.test").utf16z("bob").utf16z("nobody").u32(0);
    let r = call("ResolveNames", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    let mut b = Reader::new(body);
    b.skip(12).unwrap();
    assert_eq!((b.u8().unwrap(), b.u32().unwrap()), (0xFF, 3));
    let mids = (b.u32().unwrap(), b.u32().unwrap(), b.u32().unwrap());
    // "bob" is an exact display name of one entry (Bob) even though "Bobby Tables" also starts with it. Resolved names
    // answer MID_RESOLVED, not the entry's MId.
    assert_eq!(mids, (nspi::MID_RESOLVED, nspi::MID_RESOLVED, nspi::MID_UNRESOLVED));
    let rows = read_rows(&mut b, &mut c);
    assert_eq!(text(&rows[0][0]), "Carol Danvers");
    assert_eq!(text(&rows[1][0]), "Bob");

    // DnToMinId finds another user's legacy DN.
    let dn = crate::ids::MailboxIdentity::new(3, "carol@example.test", "Carol Danvers", "mail.example.test").legacy_dn;
    let mut w = Writer::new();
    w.u32(0).u8(1).u32(2);
    w.cstr(&dn).cstr("/o=nope/cn=x");
    w.u32(0);
    let r = call("DNToMId", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    let mut b = Reader::new(body);
    b.skip(8).unwrap();
    assert_eq!((b.u8().unwrap(), b.u32().unwrap()), (0xFF, 2));
    assert_eq!((b.u32().unwrap(), b.u32().unwrap()), (nspi::mid_for_account(3), nspi::MID_UNRESOLVED));

    // GetProps for another user and GetPropList.
    let mut w = Writer::new();
    w.u32(0).u8(1);
    Stat { current_rec: nspi::mid_for_account(3), ..Default::default() }.write(&mut w);
    w.u8(1);
    write_tag_array32(&mut w, &cols);
    w.u32(0);
    let r = call("GetProps", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    let mut w = Writer::new();
    w.u32(0).u32(nspi::mid_for_account(3)).u32(1252).u32(0);
    let r = call("GetPropList", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    assert_eq!(body[8], 0xFF);

    // CompareMinIds orders by list position; UpdateStat moves the cursor.
    let mut w = Writer::new();
    w.u32(0).u8(0).u32(nspi::mid_for_account(4)).u32(nspi::mid_for_account(2)).u32(0);
    let r = call("CompareMIds", &mut seq, w.into_vec()).await;
    seq = r.cookie("MapiSequence");
    let (_, body) = r.split();
    assert_eq!(nspi_error(body), 0);
    assert_eq!(i32::from_le_bytes(body[8..12].try_into().unwrap()), 1);
    let mut w = Writer::new();
    w.u32(0).u8(1);
    Stat { delta: 2, ..Default::default() }.write(&mut w);
    w.u8(0).u32(0);
    let r = call("UpdateStat", &mut seq, w.into_vec()).await;
    let (_, body) = r.split();
    let mut b = Reader::new(body);
    b.skip(8).unwrap();
    assert_eq!(skip_stat(&mut b).unwrap().current_rec, nspi::mid_for_account(4));
}

#[tokio::test]
async fn reconnect_with_old_cookies_replaces_the_session() {
    let e = env().await;
    let (old_ctx, old_seq) = connect(&e, "alice@example.test").await;
    let r = mapi(&e, "alice@example.test", EMSMDB, "Connect", &[("MapiContext", &old_ctx), ("MapiSequence", "stale")], connect_body("")).await;
    assert_eq!(r.code(), 0);
    let new_ctx = r.cookie("MapiContext");
    assert_ne!(new_ctx, old_ctx);
    let r = mapi(&e, "alice@example.test", EMSMDB, "Execute", &[("MapiContext", &old_ctx), ("MapiSequence", &old_seq)], execute_body(vec![], vec![], 0, Encoding::PLAIN)).await;
    assert_eq!(r.code(), 10);
}

#[path = "tests_disconnected.rs"]
mod disconnected;
