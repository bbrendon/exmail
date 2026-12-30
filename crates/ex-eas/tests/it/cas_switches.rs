//! The switches of `Set-CASMailbox` in every protocol: a mailbox nobody has set a switch on answers as before, a closed
//! protocol is refused the way Exchange refuses it, and a switch set back leaves the answers as they were.
//! The refusals are those of the lab (`analysis/120-ecp-mailbox-switches-trace.md`).

use axum::{
    Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode, header},
};
use base64::Engine;
use ex_core::Config;
use ex_directory::casmailbox::{self, Switches};
use ex_http::AppState;
use ex_store::Store;
use ex_wbxml::{Element, decode, encode, tags::folderhierarchy as fh};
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
    body: Vec<u8>,
}

impl Resp {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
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
            let body = axum::body::to_bytes(body, 1 << 26).await.unwrap().to_vec();
            Resp { status: parts.status, headers: parts.headers, body }
        }
    };
}
serve!(eas, ex_eas::handle);
serve!(ews, ex_ews::handle);
serve!(mapi, ex_mapi::handle);
serve!(owa, ex_owa::handle);
serve!(ecp, ex_ecp::handle);
serve!(autodiscover, ex_autodiscover::handle);

async fn set(e: &Env, change: impl FnOnce(&mut Switches)) {
    let mut s = casmailbox::load(&e.store, e.bob).await.unwrap();
    change(&mut s);
    let mut stored = casmailbox::edit(&e.store, e.bob).await.unwrap();
    *stored = s;
    casmailbox::save(&e.store, e.bob, &stored).await.unwrap();
}

async fn foldersync(e: &Env, version: &str) -> Resp {
    let body = encode(&Element::new(fh::FOLDER_SYNC).with(Element::text(fh::SYNC_KEY, "0")));
    let uri = "/Microsoft-Server-ActiveSync?Cmd=FolderSync&User=bob@example.com&DeviceId=DEV1&DeviceType=iPhone";
    eas(e, request("POST", uri, &[("MS-ASProtocolVersion", version), ("Content-Type", "application/vnd.ms-sync.wbxml")], body)).await
}

async fn options(e: &Env) -> Resp {
    eas(e, request("OPTIONS", "/Microsoft-Server-ActiveSync", &[], Vec::new())).await
}

#[tokio::test]
async fn activesync_off_and_on_again() {
    let e = env().await;
    assert_eq!(options(&e).await.status, StatusCode::OK);
    assert!(decode(&foldersync(&e, "14.1").await.body).unwrap().text_of(fh::STATUS) == Some("1"));
    set(&e, |s| s.active_sync = false).await;
    let r = options(&e).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert!(!r.headers.contains_key("ms-asprotocolversions") && !r.headers.contains_key("ms-server-activesync"));
    for version in ["14.0", "14.1", "16.1"] {
        let r = foldersync(&e, version).await;
        assert_eq!(r.status, StatusCode::OK, "{version}");
        assert_eq!(decode(&r.body).unwrap().text_of(fh::STATUS), Some("126"), "{version}");
    }
    assert_eq!(foldersync(&e, "12.1").await.status, StatusCode::FORBIDDEN);
    // no command object: the bare error
    let uri = "/Microsoft-Server-ActiveSync?Cmd=Nonsense&User=bob@example.com&DeviceId=DEV1&DeviceType=iPhone";
    assert_eq!(eas(&e, request("POST", uri, &[("MS-ASProtocolVersion", "14.1")], Vec::new())).await.status, StatusCode::FORBIDDEN);
    // the version test comes first, as before
    let r = eas(&e, request("GET", "/Microsoft-Server-ActiveSync", &[], Vec::new())).await;
    assert_eq!(r.status, StatusCode::HTTP_VERSION_NOT_SUPPORTED);
    set(&e, |s| s.active_sync = true).await;
    assert!(e.store.get_config(e.bob, "casmailbox.client").await.unwrap().is_none());
    assert_eq!(options(&e).await.status, StatusCode::OK);
    assert_eq!(decode(&foldersync(&e, "14.1").await.body).unwrap().text_of(fh::STATUS), Some("1"));
}

/// A stored value the server cannot read neither opens nor closes the mailbox: the request fails.
#[tokio::test]
async fn unreadable_switches_fail_the_request() {
    let e = env().await;
    e.store.set_config(e.bob, "casmailbox.client", Some(&serde_json::json!("nonsense"))).await.unwrap();
    assert_eq!(options(&e).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(get_folder(&e, "python").await.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(owa(&e, request("GET", "/owa/", &[], Vec::new())).await.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(connect(&e).await.headers["x-responsecode"], "1");
}

async fn get_folder(e: &Env, agent: &str) -> Resp {
    let soap = r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"><soap:Body><m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape><m:FolderIds><t:DistinguishedFolderId Id="inbox"/></m:FolderIds></m:GetFolder></soap:Body></soap:Envelope>"#;
    ews(e, request("POST", "/EWS/Exchange.asmx", &[("Content-Type", "text/xml; charset=utf-8"), ("User-Agent", agent)], soap.into())).await
}

#[tokio::test]
async fn ews_access_settings() {
    let e = env().await;
    assert!(get_folder(&e, "python").await.text().contains("NoError"));
    set(&e, |s| s.ews_enabled = Some(false)).await;
    for agent in ["python", "Microsoft Office Outlook 16.0", "MacOutlook", "Microsoft-Entourage"] {
        let r = get_folder(&e, agent).await;
        assert_eq!((r.status, r.body.len()), (StatusCode::FORBIDDEN, 0), "{agent}");
        assert_eq!(r.headers[header::CACHE_CONTROL], "private");
    }
    assert!(get_folder(&e, "OutlookGroupsAppService/1").await.text().contains("NoError"));
    let photo = ews(&e, request("GET", "/EWS/Exchange.asmx/s/GetUserPhoto?email=bob@example.com&size=HR96x96", &[], Vec::new())).await;
    assert_eq!(photo.status, StatusCode::FORBIDDEN);
    // the front pages of the service are no mailbox access
    assert_eq!(ews(&e, request("GET", "/EWS/Exchange.asmx", &[], Vec::new())).await.status, StatusCode::OK);
    set(&e, |s| {
        s.ews_enabled = Some(true);
        s.ews_allow_outlook = Some(false);
    })
    .await;
    assert_eq!(get_folder(&e, "Microsoft Outlook").await.status, StatusCode::FORBIDDEN);
    assert!(get_folder(&e, "python").await.text().contains("NoError"));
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

/// The `StatusCode` and `ErrorCode` of a MAPI/HTTP answer (after the chunk headers of the response).
fn codes(r: &Resp) -> (u32, u32) {
    let at = r.body.windows(4).position(|w| w == b"\r\n\r\n").expect("the DONE block") + 4;
    let word = |i: usize| u32::from_le_bytes(r.body[at + i..at + i + 4].try_into().unwrap());
    (word(0), word(4))
}

async fn bind(e: &Env) -> Resp {
    let mut body = Vec::new();
    body.extend(0u32.to_le_bytes());
    body.push(0xff);
    for v in [0u32, 0, 0, 0, 0, 0, 1252, 0x409, 0x409, 0] {
        body.extend(v.to_le_bytes());
    }
    mapi(e, request("POST", "/mapi/nspi/?MailboxId=x@example.com", &mapi_headers("Bind"), body)).await
}

#[tokio::test]
async fn mapi_off() {
    let e = env().await;
    assert_eq!(codes(&connect(&e).await), (0, 0));
    assert_eq!(codes(&bind(&e).await), (0, 0));
    set(&e, |s| s.mapi = false).await;
    assert_eq!(codes(&connect(&e).await), (0, 0x7D8));
    assert_eq!(codes(&bind(&e).await), (0, 0x8007_0005));
}

#[tokio::test]
async fn outlook_on_the_web_off() {
    let e = env().await;
    let before = owa(&e, request("GET", "/owa/ping.owa", &[], Vec::new())).await.status;
    set(&e, |s| s.owa = false).await;
    let r = owa(&e, request("GET", "/owa/", &[], Vec::new())).await;
    assert_eq!(r.status, StatusCode::FOUND);
    let to = r.headers[header::LOCATION].to_str().unwrap().to_owned();
    assert!(to.starts_with("/owa/auth/errorfe.aspx?httpCode=500&msg=531497785&owaError=Microsoft.Exchange.Data.Storage.AccountDisabledException&owaVer=15.2.2562.57&be=MAIL&ts="), "{to}");
    assert!(to.ends_with("&rt=Form15&et=DefaultPage"), "{to}");
    assert_eq!(r.headers["x-owasupplevel"], "TenantAdmin");
    let page = owa(&e, request("GET", &to, &[], Vec::new())).await;
    assert_eq!(page.status, StatusCode::INTERNAL_SERVER_ERROR);
    for path in ["/owa/sessiondata.ashx", "/owa/service.svc?action=GetFolder"] {
        let r = owa(&e, request("POST", path, &[], Vec::new())).await;
        assert_eq!((r.status, r.text().as_str()), (StatusCode::INTERNAL_SERVER_ERROR, "Your account has been disabled."), "{path}");
        assert_eq!(r.headers["x-owaerrormessageid"], "ErrorAccountDisabled");
    }
    // the request cannot name itself OWA for Devices to get past the switch
    let r = owa(&e, request("POST", "/owa/service.svc?action=GetFolder", &[("X-OWA-Protocol", "MOWA"), ("User-Agent", "x MOWA")], Vec::new())).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    // the other protocols and the control panel do not ask this switch
    assert_eq!(options(&e).await.status, StatusCode::OK);
    set(&e, |s| {
        s.owa = true;
        s.owa_for_devices = false;
    })
    .await;
    let r = owa(&e, request("POST", "/owa/service.svc?action=GetFolder", &[("X-OWA-Protocol", "MOWA")], Vec::new())).await;
    assert_eq!(r.status, StatusCode::PRECONDITION_FAILED);
    assert!(r.text().contains("OwaMowaDisabledException"));
    assert_eq!(owa(&e, request("GET", "/owa/ping.owa", &[], Vec::new())).await.status, before);
}

#[tokio::test]
async fn admin_center_off() {
    let e = env().await;
    let get = |path: &str| request("GET", path, &[], Vec::new());
    let before = ecp(&e, get("/ecp/")).await.status;
    set(&e, |s| s.ecp = false).await;
    for path in ["/ecp/", "/ecp/default.aspx", "/ecp/PersonalSettings/HomePage.aspx", "/ecp/RulesEditor/InboxRules.slab"] {
        let r = ecp(&e, get(path)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{path}");
        assert_eq!(r.headers["x-ecp-error"], "Microsoft.Exchange.Configuration.Authorization.CmdletAccessDeniedException");
    }
    let r = ecp(&e, request("POST", "/ecp/RulesEditor/InboxRules.svc/GetList", &[("Content-Type", "application/json")], b"{}".to_vec())).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(r.text().contains("JsonFaultDetail:ECP") && r.text().contains("EXAMPLE\\\\bob"), "{}", r.text());
    assert_eq!(ecp(&e, get("/ecp/logoff.aspx")).await.status, StatusCode::FOUND);
    set(&e, |s| s.ecp = true).await;
    assert_eq!(ecp(&e, get("/ecp/")).await.status, before);
}

async fn pox(e: &Env) -> String {
    let body = r#"<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006"><Request><EMailAddress>bob@example.com</EMailAddress><AcceptableResponseSchema>http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a</AcceptableResponseSchema></Request></Autodiscover>"#;
    autodiscover(e, request("POST", "/autodiscover/autodiscover.xml", &[("Content-Type", "text/xml"), ("X-MapiHttpCapability", "1")], body.into())).await.text()
}

#[tokio::test]
async fn autodiscover_without_mapi() {
    let e = env().await;
    let before = pox(&e).await;
    assert!(before.contains("<Type>mapiHttp</Type>") || before.contains("Type=\"mapiHttp\""), "{before}");
    set(&e, |s| s.mapi = false).await;
    let off = pox(&e).await;
    assert!(off.contains("<Type>WEB</Type>"), "{off}");
    for gone in ["mapiHttp", "<Type>EXCH</Type>", "<Type>EXPR</Type>", "<Type>EXHTTP</Type>", "<ASUrl>", "<OABUrl>"] {
        assert!(!off.contains(gone), "{gone}: {off}");
    }
    set(&e, |s| s.mapi = true).await;
    assert_eq!(pox(&e).await, before);
}
