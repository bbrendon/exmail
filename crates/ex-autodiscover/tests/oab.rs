use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode},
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

struct Env {
    _dir: tempfile::TempDir,
    app: Router,
    store: Store,
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let config: Config = toml::from_str(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = \"{}\"\n[listen]\nhttps = \"0.0.0.0:443\"\nimaps = \"0.0.0.0:993\"\nsubmission = \"0.0.0.0:587\"\n",
        dir.path().display()
    ))
    .unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let a = store.create_account("bob@example.com", "Bob Smith", Some(&ex_auth::hash_password("pw"))).await.unwrap();
    store.add_address(a.id, "robert@example.com").await.unwrap();
    store.create_account("eve@example.com", "Eve", Some(&ex_auth::hash_password("pw2"))).await.unwrap();
    let state = AppState { config: Arc::new(config), store: store.clone(), tls: None };
    async fn h(State(s): State<AppState>, req: Request) -> Response {
        ex_autodiscover::handle(s, req).await
    }
    Env { _dir: dir, app: Router::new().fallback(h).with_state(state), store }
}

fn basic(user: &str, pw: &str) -> String {
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}")))
}

async fn send(env: &Env, method: Method, uri: &str, auth: Option<&str>, headers: &[(&str, &str)], body: &str) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut b = Request::builder().method(&method).uri(uri);
    if let Some(a) = auth {
        b = b.header("Authorization", a);
    }
    if method == Method::POST && !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
        b = b.header("Content-Type", "text/xml; charset=utf-8");
    }
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = env.app.clone().oneshot(b.body(Body::from(body.to_owned())).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
}

fn pox(ns: &str, schema: &str, email: &str) -> String {
    format!(r#"<?xml version="1.0" encoding="utf-8"?><Autodiscover xmlns="{ns}"><Request><EMailAddress>{email}</EMailAddress><AcceptableResponseSchema>{schema}</AcceptableResponseSchema></Request></Autodiscover>"#)
}

fn soap(version: Option<&str>, settings: &[&str], users: &[&str]) -> String {
    let header = version.map(|v| format!("<a:RequestedServerVersion>{v}</a:RequestedServerVersion>")).unwrap_or_default();
    let users: String = users.iter().map(|u| format!("<a:User><a:Mailbox>{u}</a:Mailbox></a:User>")).collect();
    let settings: String = settings.iter().map(|s| format!("<a:Setting>{s}</a:Setting>")).collect();
    format!(r#"<?xml version="1.0" encoding="utf-8"?>
<soap:Envelope xmlns:a="http://schemas.microsoft.com/exchange/2010/Autodiscover" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/">
  <soap:Header>{header}<wsa:Action>http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings</wsa:Action></soap:Header>
  <soap:Body><a:GetUserSettingsRequestMessage><a:Request><a:Users>{users}</a:Users><a:RequestedSettings>{settings}</a:RequestedSettings></a:Request></a:GetUserSettingsRequestMessage></soap:Body>
</soap:Envelope>"#)
}

/// The OAB URL:
/// `https://<host>/OAB/<oab guid>/` in the EXCH and EXPR blocks, after OOFUrl and before ServerExclusiveConnect; in the
/// EXHTTP blocks of a MAPI/HTTP answer (which has no EXCH/EXPR); in SOAP as InternalOABUrl and ExternalOABUrl.
#[tokio::test]
async fn oab_url_in_pox_and_soap() {
    let e = env().await;
    let auth = basic("bob@example.com", "pw");
    let guid = e.store.oab_guid().await.unwrap();
    let url = format!("https://mail.example.com/OAB/{guid}/");
    let oab = format!("<OABUrl>{url}</OABUrl>");
    let outlook = [("User-Agent", "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.4266; Pro)")];

    // RPC answer: EXCH and EXPR carry it, then EXHTTP for a client that reads those.
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &outlook, &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    assert_eq!(body.matches(&oab).count(), 4, "EXCH, EXPR and two EXHTTP blocks: {body}");
    let block = |ty: &str| {
        let i = body.find(&format!("<Type>{ty}</Type>")).unwrap_or_else(|| panic!("no {ty} in {body}"));
        let end = body[i..].find("</Protocol>").unwrap() + i;
        body[i..end].to_owned()
    };
    for ty in ["EXCH", "EXPR", "EXHTTP"] {
        let b = block(ty);
        let (oof, o, sec) = (b.find("<OOFUrl>").unwrap(), b.find(&oab).unwrap(), b.find("<ServerExclusiveConnect>").unwrap());
        assert!(oof < o && o < sec, "{ty}: {b}");
    }
    assert!(body.find("<Type>WEB</Type>").unwrap() < body.find("<Type>EXHTTP</Type>").unwrap());
    // A client that does not read EXHTTP nodes does not get them; the other blocks still carry the URL.
    let (_, _, plain) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    assert!(!plain.contains("EXHTTP") && plain.matches(&oab).count() == 2, "{plain}");
    let (_, _, flagged) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("X-ClientCanHandle", "ExHttpInfo,Negotiate")], &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    assert!(flagged.contains("<Type>EXHTTP</Type>"), "{flagged}");

    // MAPI/HTTP answer: no EXCH/EXPR, the EXHTTP blocks hold the URL.
    let mut headers = outlook.to_vec();
    headers.push(("X-MapiHttpCapability", "1"));
    let (_, _, mapi) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &headers, &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    assert!(mapi.contains("mapiHttp") && !mapi.contains("<ServerDN>") && mapi.matches(&oab).count() == 2, "{mapi}");

    // The GUID is stable.
    assert_eq!(e.store.oab_guid().await.unwrap(), guid);

    let req = soap(Some("Exchange2013"), &["InternalOABUrl", "ExternalOABUrl"], &["bob@example.com"]);
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[], &req).await;
    for n in ["InternalOABUrl", "ExternalOABUrl"] {
        assert!(body.contains(&format!("<UserSetting i:type=\"StringSetting\"><Name>{n}</Name><Value>{url}</Value></UserSetting>")), "{body}");
    }
}

