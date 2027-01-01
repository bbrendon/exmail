//! Every kind of Autodiscover answer on a server whose virtual directories have no URL set, byte for byte as before
//! `InternalUrl`/`ExternalUrl` existed (`data/urls-unset.golden`, recorded from the code before that change). Outlook
//! profiles and phones depend on these answers. GUIDs of the store are replaced by `GUID`.
//!
//! `UPDATE_GOLDEN=1` rewrites the file; only do that for a deliberate change of an answer.

use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::Method,
    response::Response,
};
use base64::Engine;
use ex_core::Config;
use ex_http::AppState;
use ex_store::Store;
use http_body_util::BodyExt;
use std::sync::Arc;
use tower::ServiceExt;

const OL_REQ: &str = "http://schemas.microsoft.com/exchange/autodiscover/outlook/requestschema/2006";
const OL_RESP: &str = "http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a";
const MS_REQ: &str = "http://schemas.microsoft.com/exchange/autodiscover/mobilesync/requestschema/2006";
const MS_RESP: &str = "http://schemas.microsoft.com/exchange/autodiscover/mobilesync/responseschema/2006";

const SETTINGS: &[&str] = &[
    "UserDisplayName", "UserDN", "UserDeploymentId", "InternalMailboxServer", "InternalRpcClientServer", "InternalMailboxServerDN",
    "InternalEcpUrl", "InternalEcpVoicemailUrl", "InternalEcpEmailSubscriptionsUrl", "InternalEcpTextMessagingUrl",
    "InternalEcpDeliveryReportUrl", "InternalEcpRetentionPolicyTagsUrl", "InternalEcpPublishingUrl", "InternalEcpPhotoUrl",
    "InternalEcpTeamMailboxUrl", "InternalEcpTeamMailboxCreatingUrl", "InternalEcpTeamMailboxEditingUrl",
    "InternalEcpExtensionInstallationUrl", "InternalEwsUrl", "InternalEmwsUrl", "InternalOABUrl", "InternalWebClientUrls",
    "PublicFolderServer", "ExternalMailboxServer", "ExternalMailboxServerRequiresSSL", "ExternalEcpUrl",
    "ExternalEcpDeliveryReportUrl", "ExternalEcpEmailSubscriptionsUrl", "ExternalEwsUrl", "ExternalEmwsUrl", "ExternalOABUrl",
    "ExternalWebClientUrls", "EwsPartnerUrl", "InternalRpcHttpServer", "InteropExternalEwsUrl", "MapiHttpEnabled",
    "MapiHttpUrls", "ExternalEwsVersion", "AlternateMailboxes", "EcpDeliveryReportUrlFragment", "EcpPhotoUrlFragment",
];

async fn app(owa: bool) -> (tempfile::TempDir, Router, Store) {
    let dir = tempfile::tempdir().unwrap();
    let owa = if owa { format!("[owa]\nclient_dir = \"{}\"\n", dir.path().display()) } else { String::new() };
    let config: Config = toml::from_str(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = \"{}\"\n[listen]\nhttps = \"0.0.0.0:443\"\nimaps = \"0.0.0.0:993\"\nsubmission = \"0.0.0.0:587\"\n{owa}",
        dir.path().display()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    store.create_account("bob@example.com", "Bob Smith", Some(&ex_auth::hash_password("pw"))).await.unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    async fn h(State(s): State<AppState>, req: Request) -> Response {
        ex_autodiscover::handle(s, req).await
    }
    (dir, Router::new().fallback(h).with_state(state), store)
}

/// Replaces every GUID (8-4-4-4-12 hex digits) by `GUID` and the time of an error document by `T`.
fn no_guids(s: &str) -> String {
    let b = s.as_bytes();
    let is_guid = |i: usize| i + 36 <= b.len() && (0..36).all(|k| if [8, 13, 18, 23].contains(&k) { b[i + k] == b'-' } else { b[i + k].is_ascii_hexdigit() });
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if is_guid(i) {
            out.extend_from_slice(b"GUID");
            i += 36;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    let text = String::from_utf8(out).unwrap();
    // the error document carries the time of the request
    text.lines()
        .map(|l| match l.split_once("Time=\"").and_then(|(a, b)| Some((a, b.split_once('"')?.1))) {
            Some((a, rest)) => format!("{a}Time=\"T\"{rest}\n"),
            None => format!("{l}\n"),
        })
        .collect()
}

async fn send(app: &Router, method: Method, uri: &str, headers: &[(&str, &str)], body: &str) -> String {
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("bob@example.com:pw"));
    let mut b = Request::builder().method(&method).uri(uri).header("Authorization", auth);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = app.clone().oneshot(b.body(Body::from(body.to_owned())).unwrap()).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    format!("{status}\n{}", String::from_utf8_lossy(&bytes))
}

fn pox(ns: &str, schema: &str) -> String {
    format!(r#"<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{ns}"><Request><EMailAddress>bob@example.com</EMailAddress><AcceptableResponseSchema>{schema}</AcceptableResponseSchema></Request></Autodiscover>"#)
}

fn soap(action: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><soap:Envelope xmlns:a="http://schemas.microsoft.com/exchange/2010/Autodiscover" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/"><soap:Header><a:RequestedServerVersion>Exchange2013</a:RequestedServerVersion><wsa:Action>http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/{action}</wsa:Action></soap:Header><soap:Body>{body}</soap:Body></soap:Envelope>"#
    )
}

/// Every answer kind, with and without OWA configured.
async fn answers() -> String {
    let mut out = String::new();
    for owa in [true, false] {
        let (_dir, app, _store) = app(owa).await;
        let xml = ("Content-Type", "text/xml; charset=utf-8");
        let settings: String = SETTINGS.iter().map(|s| format!("<a:Setting>{s}</a:Setting>")).collect();
        let user = soap("GetUserSettings", &format!("<a:GetUserSettingsRequestMessage><a:Request><a:Users><a:User><a:Mailbox>bob@example.com</a:Mailbox></a:User></a:Users><a:RequestedSettings>{settings}</a:RequestedSettings></a:Request></a:GetUserSettingsRequestMessage>"));
        let domain = soap("GetDomainSettings", "<a:GetDomainSettingsRequestMessage><a:Request><a:Domains><a:Domain>example.com</a:Domain></a:Domains><a:RequestedSettings><a:Setting>ExternalEwsUrl</a:Setting><a:Setting>ExternalEwsVersion</a:Setting></a:RequestedSettings></a:Request></a:GetDomainSettingsRequestMessage>");
        let ol = pox(OL_REQ, OL_RESP);
        let mut add = |name: &str, answer: String| {
            out.push_str(&format!("=== owa={owa} {name}\n{}\n", no_guids(&answer)));
        };
        for (name, headers) in [
            ("pox outlook", vec![xml]),
            ("pox outlook mapi", vec![xml, ("X-MapiHttpCapability", "1")]),
            ("pox outlook ua", vec![xml, ("User-Agent", "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.20527; Pro)"), ("X-MapiHttpCapability", "1")]),
        ] {
            add(name, send(&app, Method::POST, "/autodiscover/autodiscover.xml", &headers, &ol).await);
        }
        add("pox mobilesync", send(&app, Method::POST, "/autodiscover/autodiscover.xml", &[xml], &pox(MS_REQ, MS_RESP)).await);
        add("pox probe", send(&app, Method::GET, "/autodiscover/autodiscover.xml", &[], "").await);
        for (name, body, action) in [("soap user", &user, "GetUserSettings"), ("soap domain", &domain, "GetDomainSettings")] {
            let action = format!("\"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/{action}\"");
            add(name, send(&app, Method::POST, "/autodiscover/autodiscover.svc", &[xml, ("SOAPAction", &action)], body).await);
        }
        for p in ["ActiveSync", "Ews", "Rest", "AutodiscoverV1", "OutlookMeetingScheduler", "Substrate", "Other"] {
            add(&format!("v2 {p}"), send(&app, Method::GET, &format!("/autodiscover/autodiscover.json/v1.0/bob@example.com?Protocol={p}"), &[], "").await);
        }
    }
    out
}

#[tokio::test]
async fn answers_without_urls_are_unchanged() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/urls-unset.golden");
    let mine = answers().await;
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, &mine).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap();
    if mine != want {
        let at = mine.lines().zip(want.lines()).position(|(a, b)| a != b);
        let i = at.unwrap_or_else(|| mine.lines().count().min(want.lines().count()));
        panic!("answers differ at line {i}:\n got {:?}\nwant {:?}", mine.lines().nth(i), want.lines().nth(i));
    }
}

async fn cmdlet(store: &Store, dir: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let env = ex_directory::shell::Env {
        hostname: "mail.example.com".into(),
        domains: vec!["example.com".into()],
        hash_password: Box::new(|p| p.into()),
        nt_hash: Box::new(|_| [0; 16]),
        data_dir: dir.to_path_buf(),
        devices: None,
        inbox_rules: None,
        dkim: None,
        certificates: None,
    };
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    match ex_directory::shell::run(store, &env, &args, &mut out, &mut err).await {
        Ok(()) => Ok(format!("{}{}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&err))),
        Err(e) => Err(e.to_string()),
    }
}

/// The values of one element in document order.
fn values(xml: &str, element: &str) -> Vec<String> {
    xml.split(&format!("<{element}>")).skip(1).filter_map(|p| p.split_once('<')).map(|(v, _)| v.to_owned()).collect()
}

fn setting(xml: &str, name: &str) -> Option<String> {
    let rest = xml.split_once(&format!("<Name>{name}</Name>"))?.1;
    rest.split_once("<Value>").map(|(_, v)| v.split('<').next().unwrap_or("").to_owned())
}

struct Fx {
    dir: tempfile::TempDir,
    app: Router,
    store: Store,
}

impl Fx {
    async fn set(&self, args: &[&str]) {
        let r = cmdlet(&self.store, self.dir.path(), args).await;
        assert!(r.is_ok(), "{args:?}: {r:?}");
    }
    async fn refused(&self, args: &[&str], text: &str) {
        let r = cmdlet(&self.store, self.dir.path(), args).await;
        assert!(r.as_ref().is_err_and(|e| e.contains(text)), "{args:?}: {r:?}");
    }
    async fn pox(&self, mapi: bool) -> String {
        let mut h = vec![("Content-Type", "text/xml; charset=utf-8")];
        if mapi {
            h.push(("X-MapiHttpCapability", "1"));
        }
        send(&self.app, Method::POST, "/autodiscover/autodiscover.xml", &h, &pox(OL_REQ, OL_RESP)).await
    }
    async fn exhttp(&self) -> String {
        let h = [("Content-Type", "text/xml"), ("User-Agent", "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.20527; Pro)")];
        send(&self.app, Method::POST, "/autodiscover/autodiscover.xml", &h, &pox(OL_REQ, OL_RESP)).await
    }
    async fn mobile(&self) -> String {
        send(&self.app, Method::POST, "/autodiscover/autodiscover.xml", &[("Content-Type", "text/xml")], &pox(MS_REQ, MS_RESP)).await
    }
    async fn soap(&self, names: &[&str]) -> String {
        let settings: String = names.iter().map(|s| format!("<a:Setting>{s}</a:Setting>")).collect();
        let body = soap("GetUserSettings", &format!("<a:GetUserSettingsRequestMessage><a:Request><a:Users><a:User><a:Mailbox>bob@example.com</a:Mailbox></a:User></a:Users><a:RequestedSettings>{settings}</a:RequestedSettings></a:Request></a:GetUserSettingsRequestMessage>"));
        let h = [("Content-Type", "text/xml"), ("SOAPAction", "\"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings\"")];
        send(&self.app, Method::POST, "/autodiscover/autodiscover.svc", &h, &body).await
    }
    async fn v2(&self, protocol: &str) -> String {
        send(&self.app, Method::GET, &format!("/autodiscover/autodiscover.json/v1.0/bob@example.com?Protocol={protocol}"), &[], "").await
    }
}

/// `Set-*VirtualDirectory -InternalUrl/-ExternalUrl`, `Get-` reads them back, Autodiscover hands them out, `$null` leaves
/// them out.
#[tokio::test]
async fn set_urls_change_autodiscover() {
    let (dir, app, store) = app(true).await;
    let f = Fx { dir, app, store };
    let ews = "EWS (Default Web Site)";
    let shown = cmdlet(&f.store, f.dir.path(), &["Get-WebServicesVirtualDirectory", "|", "fl"]).await;
    let shown = match shown {
        Ok(s) => s,
        Err(_) => cmdlet(&f.store, f.dir.path(), &["Get-WebServicesVirtualDirectory"]).await.unwrap(),
    };
    assert!(shown.contains("EWS"), "{shown}");

    // validation, as the lab answers it
    f.refused(&["Set-WebServicesVirtualDirectory", ews, "-InternalUrl", "mail.example.com/ews"], "The property value you specified, \"mail.example.com/ews\" is invalid. Please check the value and provide a valid URL Absolute.").await;
    f.refused(&["Set-WebServicesVirtualDirectory", ews, "-ExternalUrl", ""], "provide a valid URL Absolute").await;
    f.refused(&["Set-WebServicesVirtualDirectory", ews, "-ExternalUrl", "https://nohost.invalid/EWS/Exchange.asmx"], "The host specified for the \"ExternalUrl\" parameter can't be resolved.").await;
    f.refused(&["Set-MapiVirtualDirectory", "mapi (Default Web Site)", "-InternalUrl", "http://a.example.com/mapi"], "The ExternalUrl and InternalUrl parameters must use HTTPS.").await;
    f.refused(&["Set-MapiVirtualDirectory", "mapi (Default Web Site)", "-InternalUrl:$null", "-ExternalUrl:$null"], "you must specify the InternalUrl, ExternalUrl, or both.").await;
    let before = no_guids(&f.pox(false).await);

    f.set(&["Set-WebServicesVirtualDirectory", ews, "-Force", "-InternalUrl", "https://in.example.net/EWS/Exchange.asmx", "-ExternalUrl", "https://OUT.example.net/EWS/Exchange.asmx"]).await;
    let warned = cmdlet(&f.store, f.dir.path(), &["Set-OwaVirtualDirectory", "owa (Default Web Site)", "-ExternalUrl", "https://web.example.net/owa"]).await.unwrap();
    assert!(warned.contains("Please make the same change for the ECP virtual directory"), "{warned}");
    f.set(&["Set-OabVirtualDirectory", "OAB (Default Web Site)", "-ExternalUrl", "https://oab.example.net/OAB"]).await;
    f.set(&["Set-MapiVirtualDirectory", "mapi (Default Web Site)", "-ExternalUrl", "https://mapi.example.net:444/x"]).await;
    f.set(&["Set-ActiveSyncVirtualDirectory", "Microsoft-Server-ActiveSync (Default Web Site)", "-ExternalUrl", "https://eas.example.net/Microsoft-Server-ActiveSync"]).await;

    let x = no_guids(&f.pox(false).await);
    let (i, e) = ("https://in.example.net/EWS/Exchange.asmx", "https://out.example.net/EWS/Exchange.asmx");
    // EXCH, EXPR, WEB Internal, WEB External
    assert_eq!(values(&x, "ASUrl"), [i, e, i, e], "{x}");
    assert_eq!(values(&x, "EwsPartnerUrl"), [e]);
    assert_eq!(values(&x, "EcpUrl"), ["https://mail.example.com/owa/", "https://web.example.net/owa/"]);
    assert_eq!(values(&x, "OABUrl"), ["https://mail.example.com/OAB/GUID/", "https://oab.example.net/OAB/GUID/"]);
    let x = f.pox(true).await;
    assert!(x.contains("<InternalUrl>https://mail.example.com/mapi/emsmdb/?MailboxId="), "{x}");
    assert!(x.contains("<ExternalUrl>https://mapi.example.net/mapi/nspi/?MailboxId="), "{x}");
    // the internal EXHTTP block has the internal URL, the external one the external
    let x = f.exhttp().await;
    assert!(x.contains(i) && x.contains(e), "{x}");

    let names = ["InternalEwsUrl", "ExternalEwsUrl", "ExternalEcpUrl", "ExternalOABUrl", "InternalWebClientUrls"];
    let s = f.soap(&names).await;
    assert_eq!(setting(&s, "InternalEwsUrl").as_deref(), Some(i), "{s}");
    assert_eq!(setting(&s, "ExternalEwsUrl").as_deref(), Some(e));
    assert_eq!(setting(&s, "ExternalEcpUrl").as_deref(), Some("https://web.example.net/owa/"));
    assert!(f.mobile().await.contains("<Url>https://eas.example.net/Microsoft-Server-ActiveSync</Url>"));
    assert!(f.v2("Ews").await.contains("https://out.example.net/EWS/Exchange.asmx"));
    assert!(f.v2("Rest").await.contains("https://out.example.net/api"));
    assert!(f.v2("ActiveSync").await.contains("https://eas.example.net/Microsoft-Server-ActiveSync"));
    let listed = cmdlet(&f.store, f.dir.path(), &["Get-OwaVirtualDirectory"]).await.unwrap();
    assert!(!listed.is_empty());

    // $null: left out
    f.set(&["Set-WebServicesVirtualDirectory", ews, "-ExternalUrl:$null"]).await;
    f.set(&["Set-ActiveSyncVirtualDirectory", "Microsoft-Server-ActiveSync (Default Web Site)", "-ExternalUrl:$null"]).await;
    f.set(&["Set-OwaVirtualDirectory", "owa (Default Web Site)", "-ExternalUrl:$null", "-InternalUrl:$null"]).await;
    let x = f.pox(false).await;
    // only EXCH: EXPR has no external EWS, and without OWA URLs the WEB block has no side
    assert_eq!(values(&x, "ASUrl"), [i], "{x}");
    assert!(values(&x, "EwsPartnerUrl").is_empty() && values(&x, "EcpUrl").is_empty() && !x.contains("OWAUrl"), "{x}");
    let s = f.soap(&["InternalEwsUrl", "ExternalEwsUrl", "ExternalEcpUrl", "ExternalEwsVersion"]).await;
    assert_eq!(setting(&s, "InternalEwsUrl").as_deref(), Some(i));
    assert_eq!((setting(&s, "ExternalEwsUrl"), setting(&s, "ExternalEcpUrl"), setting(&s, "ExternalEwsVersion")), (None, None, None), "{s}");
    let m = f.mobile().await;
    assert!(m.contains("<Status>1</Status>") && m.contains("No external URL is available") && m.contains("<DebugData>UserMailbox</DebugData>"), "{m}");
    // v2 takes the internal URL when there is no external one
    assert!(f.v2("Ews").await.contains("https://in.example.net/EWS/Exchange.asmx"));
    f.set(&["Set-WebServicesVirtualDirectory", ews, "-InternalUrl:$null"]).await;
    let none = f.v2("Ews").await;
    assert!(none.starts_with("500") && none.contains("No ExternalUrl set for autodiscover"), "{none}");

    // the never-set state again is the answer of before
    for key in ["ews", "owa", "oab", "mapi", "activesync"] {
        f.store.reset_vdir_urls(key).await.unwrap();
    }
    assert_eq!(no_guids(&f.pox(false).await), before);
}
