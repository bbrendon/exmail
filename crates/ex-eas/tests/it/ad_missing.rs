//! A mailbox whose AD user is gone (`ad_missing`, set by `[ldap.sync]`) signs in over no HTTP protocol, and its
//! live OWA sessions end; the same account signs in again once the mark is cleared.

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode, header},
};
use base64::Engine;
use ex_core::Config;
use ex_store::Source;
use ex_http::AppState;
use ex_store::Store;
use ex_wbxml::{Element, encode, tags::folderhierarchy as fh};
use std::sync::Arc;
use tower::ServiceExt;

struct Env {
    _dir: tempfile::TempDir,
    state: AppState,
    store: Store,
    bob: i64,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let hash = ex_auth::hash_password("secret");
    let bob = store.create_account("bob@example.com", "Bob", Some(&hash)).await.unwrap();
    let config: Config = Config {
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
    Env { _dir: dir, state, store, bob: bob.id }
}

#[derive(Debug)]
struct Resp {
    status: StatusCode,
    headers: HeaderMap,
}

fn basic() -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.com:secret"))
}

fn request(method: &str, uri: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri).header(header::AUTHORIZATION, basic()).header(header::HOST, "mail.example.com");
    for (n, v) in headers {
        b = b.header(*n, *v);
    }
    b.body(Body::from(body)).unwrap()
}

macro_rules! serve {
    ($name:ident, $handle:path) => {
        async fn $name(e: &Env, req: Request<Body>) -> Resp {
            let state = e.state.clone();
            let app = Router::new().fallback(move |req: axum::extract::Request| {
                let state = state.clone();
                async move { $handle(state, req).await }
            });
            let (parts, body) = app.oneshot(req).await.unwrap().into_parts();
            drop(body);
            Resp { status: parts.status, headers: parts.headers }
        }
    };
}
serve!(eas, ex_eas::handle);
serve!(ews, ex_ews::handle);
serve!(mapi, ex_mapi::handle);
serve!(owa, ex_owa::handle);
serve!(ecp, ex_ecp::handle);
serve!(autodiscover, ex_autodiscover::handle);

async fn foldersync(e: &Env, version: &str) -> Resp {
    let body = encode(&Element::new(fh::FOLDER_SYNC).with(Element::text(fh::SYNC_KEY, "0")));
    let uri = "/Microsoft-Server-ActiveSync?Cmd=FolderSync&User=bob@example.com&DeviceId=DEV1&DeviceType=iPhone";
    eas(e, request("POST", uri, &[("MS-ASProtocolVersion", version), ("Content-Type", "application/vnd.ms-sync.wbxml")], body)).await
}

async fn options(e: &Env) -> Resp {
    eas(e, request("OPTIONS", "/Microsoft-Server-ActiveSync", &[], Vec::new())).await
}

async fn get_folder(e: &Env, agent: &str) -> Resp {
    let soap = r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"><soap:Body><m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:GetFolder></soap:Body></soap:Envelope>"#;
    ews(e, request("POST", "/EWS/Exchange.asmx", &[("Content-Type", "text/xml; charset=utf-8"), ("User-Agent", agent)], soap.into())).await
}

async fn connect(e: &Env) -> Resp {
    let dn = format!("{}\0", ex_core::ids::legacy_dn("bob@example.com"));
    let mut body = dn.into_bytes();
    for v in [0u32, 1252, 0x409, 0x409, 0] {
        body.extend(v.to_le_bytes());
    }
    mapi(e, request("POST", "/mapi/emsmdb/?MailboxId=x@example.com", &mapi_headers("Connect"), body)).await
}

fn mapi_headers(kind: &'static str) -> [(&'static str, &'static str); 3] {
    [("Content-Type", "application/mapi-http"), ("X-RequestType", kind), ("X-RequestId", "{E2EA6C1C-E61B-49E9-9CFB-38184F907552}:1")]
}

/// Marks the mailbox the way the directory sync does, or clears the mark.
async fn gone(e: &Env, on: bool) {
    e.store.set_account_source(e.bob, Source::Ad, Some("00000000000000000000000000000001"), Some("CN=Bob,DC=example,DC=com")).await.unwrap();
    e.store.sync_attr(e.bob, "ad_missing", on.then_some("1")).await.unwrap();
}

async fn statuses(e: &Env) -> Vec<StatusCode> {
    vec![
        options(e).await.status,
        foldersync(e, "14.1").await.status,
        get_folder(e, "python").await.status,
        connect(e).await.status,
        autodiscover(e, request("GET", "/autodiscover/autodiscover.json/v1.0/bob@example.com?Protocol=ActiveSync", &[], Vec::new())).await.status,
        autodiscover(e, request("POST", "/autodiscover/autodiscover.xml", &[("Content-Type", "text/xml")], Vec::new())).await.status,
    ]
}

#[tokio::test]
async fn every_http_protocol_refuses_the_password() {
    let e = env().await;
    let before = statuses(&e).await;
    assert!(!before.contains(&StatusCode::UNAUTHORIZED), "{before:?}");
    gone(&e, true).await;
    let after = statuses(&e).await;
    // Autodiscover's JSON service is anonymous.
    for (i, s) in after.iter().enumerate().filter(|(i, _)| *i != 4) {
        assert_eq!(*s, StatusCode::UNAUTHORIZED, "{i}: {after:?}");
    }
    for path in ["/owa/", "/ecp/"] {
        let r = if path == "/owa/" { owa(&e, request("GET", path, &[], Vec::new())).await } else { ecp(&e, request("GET", path, &[], Vec::new())).await };
        assert!(r.status == StatusCode::UNAUTHORIZED || r.headers.get(header::LOCATION).is_some_and(|l| l.to_str().unwrap().contains("logon.aspx")), "{path}: {r:?}");
    }
    gone(&e, false).await;
    assert_eq!(statuses(&e).await, before);
}

fn anonymous(method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> Request<Body> {
    let mut r = request(method, uri, headers, body.as_bytes().to_vec());
    r.headers_mut().remove(header::AUTHORIZATION);
    r
}

async fn logon(e: &Env) -> Resp {
    let body = "destination=%2Fowa%2F&flags=0&username=bob%40example.com&password=secret&forcedownlevel=0";
    owa(e, anonymous("POST", "/owa/auth.owa", &[("content-type", "application/x-www-form-urlencoded")], body)).await
}

fn location(r: &Resp) -> String {
    r.headers.get(header::LOCATION).map(|l| l.to_str().unwrap().to_owned()).unwrap_or_default()
}

#[tokio::test]
async fn outlook_on_the_web_sessions_end_and_the_form_refuses() {
    let e = env().await;
    gone(&e, false).await;
    let r = logon(&e).await;
    let cookies: Vec<String> = r.headers.get_all(header::SET_COOKIE).iter().map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned()).collect();
    let cookies = cookies.join("; ");
    assert!(cookies.contains("cadata="), "{r:?}");
    let page = |path: &'static str| anonymous("GET", path, &[("cookie", &cookies)], "");
    let before = (owa(&e, page("/owa/")).await, ecp(&e, page("/ecp/")).await);
    assert!(!location(&before.0).contains("logon.aspx") && !location(&before.1).contains("logon.aspx"), "{before:?}");
    gone(&e, true).await;
    for r in [owa(&e, page("/owa/")).await, ecp(&e, page("/ecp/")).await] {
        assert!(location(&r).contains("logon.aspx"), "{r:?}");
    }
    let r = logon(&e).await;
    assert!(location(&r).contains("logon.aspx") && location(&r).contains("reason=2"), "{r:?}");
}
