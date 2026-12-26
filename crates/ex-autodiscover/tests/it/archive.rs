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


fn flat(s: &str) -> String {
    s.lines().map(str::trim).collect()
}

#[tokio::test]
async fn pox_lists_the_archive_as_alternative_mailbox() {
    let env = env().await;
    let bob = env.store.account_by_address("bob@example.com").await.unwrap().unwrap();
    let ol = pox(OL_REQ, OL_RESP, "bob@example.com");
    let auth = basic("bob@example.com", "pw");
    // no archive: no AlternativeMailbox
    let (_, _, body) = send(&env, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &ol).await;
    assert!(!body.contains("AlternativeMailbox"), "{body}");
    let guid: uuid::Uuid = "3443e5de-61e4-4473-b2dc-95668302833b".parse().unwrap();
    env.store.enable_archive(bob.id, Some(guid), "Bob Archive").await.unwrap();
    env.store.set_attr(bob.id, ex_store::ARCHIVE_NAME_ATTR, "Bob Archive", ex_store::Source::Local).await.unwrap();
    // Outlook without MAPI/HTTP: LegacyDN and Server, never SmtpAddress
    let (_, _, body) = send(&env, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &ol).await;
    let dn = ex_core::ids::legacy_dn("bob@example.com");
    let want = format!("<AlternativeMailbox><Type>Archive</Type><DisplayName>Bob Archive</DisplayName><LegacyDN>{dn}/guid={guid}</LegacyDN><Server>{guid}@example.com</Server><OwnerSmtpAddress>bob@example.com</OwnerSmtpAddress></AlternativeMailbox>");
    assert!(flat(&body).contains(&want), "{body}");
    // MAPI/HTTP client: SmtpAddress instead
    let (_, _, body) = send(&env, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("X-MapiHttpCapability", "1")], &ol).await;
    assert!(flat(&body).contains(&format!("<Type>Archive</Type><DisplayName>Bob Archive</DisplayName><SmtpAddress>ExchangeGuid+{guid}@example.com</SmtpAddress><OwnerSmtpAddress>bob@example.com</OwnerSmtpAddress>")), "{body}");
    // two names: "Online Archive"
    env.store.set_attr(bob.id, ex_store::ARCHIVE_NAME_ATTR, "A\nB", ex_store::Source::Local).await.unwrap();
    let (_, _, body) = send(&env, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &ol).await;
    assert!(body.contains("<DisplayName>Online Archive</DisplayName>"), "{body}");
    // a request for the archive's own address describes the archive and lists no archive
    let (_, _, body) = send(&env, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("X-MapiHttpCapability", "1")], &pox(OL_REQ, OL_RESP, &format!("ExchangeGuid+{guid}@example.com"))).await;
    assert!(body.contains(&format!("{dn}/guid={guid}")) && body.contains(&format!("MailboxId={guid}@example.com")), "{body}");
    assert!(!body.contains("AlternativeMailbox"), "{body}");
    // another user cannot ask for it
    let (_, _, body) = send(&env, Method::POST, "/autodiscover/autodiscover.xml", Some(&basic("eve@example.com", "pw2")), &[], &pox(OL_REQ, OL_RESP, &format!("{guid}@example.com"))).await;
    assert!(body.contains("<ErrorCode>500</ErrorCode>"), "{body}");
    // disabled: gone again
    env.store.disable_archive(bob.id).await.unwrap();
    let (_, _, body) = send(&env, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &ol).await;
    assert!(!body.contains("AlternativeMailbox"), "{body}");
}

#[tokio::test]
async fn soap_alternate_mailboxes_lists_the_archive_first() {
    let env = env().await;
    let bob = env.store.account_by_address("bob@example.com").await.unwrap().unwrap();
    let guid: uuid::Uuid = "3443e5de-61e4-4473-b2dc-95668302833b".parse().unwrap();
    env.store.enable_archive(bob.id, Some(guid), "Bob Archive").await.unwrap();
    let (_, _, body) = send(&env, Method::POST, "/autodiscover/autodiscover.svc", Some(&basic("bob@example.com", "pw")), &[], &soap(Some("Exchange2013"), &["AlternateMailboxes"], &["bob@example.com"])).await;
    let b = flat(&body);
    assert!(b.contains("<AlternateMailbox><Type>Archive</Type><DisplayName>Online Archive</DisplayName>"), "{body}");
    assert!(b.contains(&format!("<Server>{guid}@example.com</Server>")), "{body}");
}
