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
const MS_REQ: &str = "http://schemas.microsoft.com/exchange/autodiscover/mobilesync/requestschema/2006";
const MS_RESP: &str = "http://schemas.microsoft.com/exchange/autodiscover/mobilesync/responseschema/2006";

struct Env {
    _dir: tempfile::TempDir,
    app: Router,
    store: Store,
}

async fn env() -> Env {
    env_with(false).await
}

/// `owa`: `[owa] client_dir` is set, so Outlook on the web (and its option pages) is served.
async fn env_with(owa: bool) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let client = dir.path().join("owa-client");
    std::fs::create_dir(&client).unwrap();
    let owa = if owa { format!("[owa]\nclient_dir = \"{}\"\n", client.display()) } else { String::new() };
    let config: Config = toml::from_str(&format!(
        "hostname = \"mail.example.com\"\ndomains = [\"example.com\"]\ndata_dir = \"{}\"\n[listen]\nhttps = \"0.0.0.0:443\"\nimaps = \"0.0.0.0:993\"\nsubmission = \"0.0.0.0:587\"\n{owa}",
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

#[tokio::test]
async fn pox_requires_auth_with_empty_401() {
    let e = env().await;
    let (s, h, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", None, &[], &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // IIS order: Negotiate, NTLM, Basic.
    let offers: Vec<_> = h.get_all("www-authenticate").iter().map(|v| v.to_str().unwrap()).collect();
    assert_eq!(offers[..2], ["Negotiate", "NTLM"]);
    assert!(offers[2].starts_with("Basic realm="));
    // Live capture: empty body and X-CasErrorCode, no error-600 document.
    assert!(body.is_empty(), "{body}");
    assert_eq!(h.get("x-caserrorcode").unwrap(), "UnauthenticatedRequest");
    let (s, ..) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&basic("bob@example.com", "bad")), &[], "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn pox_outlook_settings() {
    let e = env().await;
    let auth = basic("bob@example.com", "pw");
    let (s, h, body) = send(&e, Method::POST, "/AutoDiscover/AutoDiscover.xml", Some(&auth),
        &[("User-Agent", "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.4266; Pro)")],
        &pox(OL_REQ, OL_RESP, "robert@example.com")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h.get("content-type").unwrap(), "text/xml; charset=utf-8");
    assert!(body.starts_with("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Autodiscover xmlns=\"http://schemas.microsoft.com/exchange/autodiscover/responseschema/2006\">"), "{body}");
    for needle in [
        "<Response xmlns=\"http://schemas.microsoft.com/exchange/autodiscover/outlook/responseschema/2006a\">",
        "<DisplayName>Bob Smith</DisplayName>",
        "<AutoDiscoverSMTPAddress>bob@example.com</AutoDiscoverSMTPAddress>",
        "<LegacyDN>/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=",
        "<AccountType>email</AccountType>",
        "<Action>settings</Action>",
        "<MicrosoftOnline>False</MicrosoftOnline>",
        "<ConsumerMailbox>False</ConsumerMailbox>",
        "<Type>EXCH</Type>",
        "<Type>EXPR</Type>",
        "<EwsUrl>https://mail.example.com/EWS/Exchange.asmx</EwsUrl>",
        "<ServerVersion>73C28A02</ServerVersion>",
    ] {
        assert!(body.contains(needle), "missing {needle} in\n{body}");
    }
    // User block order: DisplayName, LegacyDN, AutoDiscoverSMTPAddress, DeploymentId.
    let i = |s: &str| body.find(s).unwrap();
    assert!(i("<DisplayName>") < i("<LegacyDN>") && i("<LegacyDN>") < i("<AutoDiscoverSMTPAddress>") && i("<AutoDiscoverSMTPAddress>") < i("<DeploymentId>"));
    // A client that announces MAPI/HTTP gets the mapiHttp block in place of EXCH/EXPR (the organization's
    // MapiHttpEnabled defaults to True) ...
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("X-MapiHttpCapability", "1")], &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    assert!(body.contains("<Protocol Type=\"mapiHttp\" Version=\"1\">") && !body.contains("<ServerDN>"), "{body}");
    assert!(body.contains("/mapi/emsmdb/?MailboxId=") && body.contains("/mapi/nspi/?MailboxId="), "{body}");
    // ... unless the organization turned it off.
    e.store.set_org_mapi_http_enabled(false).await.unwrap();
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("X-MapiHttpCapability", "1")], &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    assert!(!body.contains("mapiHttp") && body.contains("<ServerDN>"), "{body}");
    e.store.set_org_mapi_http_enabled(true).await.unwrap();
    // Other recipients can be looked up; unknown ones are error 500.
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &pox(OL_REQ, OL_RESP, "eve@example.com")).await;
    assert!(body.contains("<DisplayName>Eve</DisplayName>") && !body.contains("ConsumerMailbox"));
    let (s, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &pox(OL_REQ, OL_RESP, "nobody@example.com")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("<ErrorCode>500</ErrorCode>") && body.contains("The email address can't be found."), "{body}");
}

#[tokio::test]
async fn pox_mobilesync_and_errors() {
    let e = env().await;
    let auth = basic("bob", "pw"); // bare user name, completed with the default domain
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &pox(MS_REQ, MS_RESP, "bob@example.com")).await;
    for needle in ["<Culture>en:us</Culture>", "<EMailAddress>bob@example.com</EMailAddress>", "<Type>MobileSync</Type>",
        "<Url>https://mail.example.com/Microsoft-Server-ActiveSync</Url>", "<Name>https://mail.example.com/Microsoft-Server-ActiveSync</Name>"] {
        assert!(body.contains(needle), "missing {needle} in\n{body}");
    }
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &pox(MS_REQ, MS_RESP, "ghost@example.com")).await;
    assert!(body.contains("<Status>2</Status>") && body.contains("Cannot find the e-mail address."), "{body}");
    assert!(body.find("<Status>").unwrap() < body.find("<Message>").unwrap());

    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &pox(OL_REQ, MS_RESP, "bob@example.com")).await;
    assert!(body.contains("<ErrorCode>601</ErrorCode>"), "{body}");
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], "<garbage").await;
    assert!(body.contains("<ErrorCode>600</ErrorCode>"), "{body}");
    let (s, h, body) = send(&e, Method::GET, "/autodiscover/autodiscover.xml", Some(&auth), &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h.get("x-soap-enabled").unwrap(), "True");
    assert!(body.contains("<ErrorCode>600</ErrorCode>"));
}

#[tokio::test]
async fn v2_json() {
    let e = env().await;
    let (s, h, body) = send(&e, Method::GET, "/autodiscover/autodiscover.json?Email=bob%40example.com&Protocol=ActiveSync", None, &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h.get("content-type").unwrap(), "application/json; charset=utf-8");
    assert_eq!(body, r#"{"Protocol":"ActiveSync","Url":"https://mail.example.com/Microsoft-Server-ActiveSync"}"#);
    // Anti-farming: unknown users get the same answer.
    let (s, _, body) = send(&e, Method::GET, "/autodiscover/autodiscover.json/v1.0/nobody@example.com?Protocol=ews", None, &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body, r#"{"Protocol":"ews","Url":"https://mail.example.com/EWS/Exchange.asmx"}"#);

    let (s, h, body) = send(&e, Method::GET, "/autodiscover/autodiscover.json?Email=bob@example.com", None, &[], "").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(h.get("jsonerror").unwrap(), "true");
    assert!(body.contains("MandatoryParameterMissing"));
    let (s, ..) = send(&e, Method::GET, "/autodiscover/autodiscover.json?Email=bad&Protocol=Ews", None, &[], "").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Live capture: an unknown protocol is not an error; Exchange answers with its REST URL.
    let (s, h, body) = send(&e, Method::GET, "/autodiscover/autodiscover.json?Email=bob@example.com&Protocol=Nope", None, &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h.get("content-type").unwrap(), "application/json; charset=utf-8");
    assert_eq!(body, r#"{"Protocol":"Nope","Url":"https://mail.example.com/api"}"#);
    let (s, ..) = send(&e, Method::GET, "/autodiscover/autodiscover.json/v1.0/", None, &[], "").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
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

#[tokio::test]
async fn soap_get_user_settings() {
    let e = env().await;
    let auth = basic("bob@example.com", "pw");
    let req = soap(Some("Exchange2013"), &["UserDisplayName", "ExternalEwsUrl", "ExternalImap4Connections", "Bogus", "InternalUMUrl"], &["bob@example.com", "ghost@example.com"]);
    let (s, ..) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", None, &[], &req).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[], &req).await;
    assert_eq!(s, StatusCode::OK);
    for needle in [
        "<h:MajorVersion>15</h:MajorVersion><h:MinorVersion>2</h:MinorVersion><h:MajorBuildNumber>2562</h:MajorBuildNumber><h:MinorBuildNumber>57</h:MinorBuildNumber>",
        "<ErrorCode>NoError</ErrorCode><ErrorMessage/><UserResponses>",
        "<UserSetting i:type=\"StringSetting\"><Name>UserDisplayName</Name><Value>Bob Smith</Value></UserSetting>",
        "<Name>ExternalEwsUrl</Name><Value>https://mail.example.com/EWS/Exchange.asmx</Value>",
        "<ProtocolConnection><Hostname>mail.example.com</Hostname><Port>993</Port><EncryptionMethod>SSL</EncryptionMethod></ProtocolConnection>",
        "<ErrorMessage>Bogus is an invalid user setting.</ErrorMessage><SettingName>Bogus</SettingName>",
        "<ErrorCode>InvalidUser</ErrorCode><ErrorMessage>Invalid user 'ghost@example.com' specified. </ErrorMessage>",
    ] {
        assert!(body.contains(needle), "missing {needle} in\n{body}");
    }
    assert!(!body.contains("InternalUMUrl"), "settings without a value are omitted");

    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[], &soap(None, &["UserDisplayName"], &["bob@example.com"])).await;
    assert!(body.contains("The RequestedServerVersion header is missing or invalid."), "{body}");
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[], &soap(Some("Exchange2013"), &[], &["bob@example.com"])).await;
    assert!(body.contains("No user settings have been requested."));
    let (s, ..) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[], "<x/>").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, h, _) = send(&e, Method::GET, "/autodiscover/autodiscover.svc", Some(&auth), &[], "").await;
    assert_eq!((s, h.get("location").unwrap().to_str().unwrap()), (StatusCode::FOUND, "/autodiscover/Services.wsdl"));
    let (s, _, body) = send(&e, Method::GET, "/autodiscover/Services.wsdl", Some(&auth), &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.contains("wsdl:definitions"));
}

/// Automapped mailboxes and the public folder mailbox in the Outlook document.
#[tokio::test]
async fn pox_outlook_lists_automapped_mailboxes_and_the_public_folder_mailbox() {
    use ex_store::{AccountKind, Trustee, mailbox_rights};
    let e = env().await;
    let s = &e.store;
    let bob = s.account_by_address("bob@example.com").await.unwrap().unwrap();
    let sales = s.create_account_kind("sales@example.com", "Sales Team", AccountKind::Shared, None).await.unwrap();
    let quiet = s.create_account_kind("quiet@example.com", "Quiet Box", AccountKind::Shared, None).await.unwrap();
    let readonly = s.create_account_kind("books@example.com", "Books", AccountKind::Shared, None).await.unwrap();
    s.grant_mailbox_rights(sales.id, Trustee::Account(bob.id), mailbox_rights::FULL_ACCESS, Some(true)).await.unwrap();
    s.grant_mailbox_rights(quiet.id, Trustee::Account(bob.id), mailbox_rights::FULL_ACCESS, Some(false)).await.unwrap();
    s.grant_mailbox_rights(readonly.id, Trustee::Account(bob.id), mailbox_rights::SEND_AS, None).await.unwrap();
    let auth = basic("bob", "pw");
    let post = |hs: Vec<(&'static str, &'static str)>| {
        let (e, auth) = (&e, auth.clone());
        async move { send(e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &hs, &pox(OL_REQ, OL_RESP, "bob@example.com")).await.2 }
    };
    let body = post(vec![("X-MapiHttpCapability", "1")]).await;
    let flat = |b: &str| b.lines().map(str::trim).collect::<String>();
    assert!(flat(&body).contains("<AlternativeMailbox><Type>Delegate</Type><DisplayName>Sales Team</DisplayName><SmtpAddress>sales@example.com</SmtpAddress><OwnerSmtpAddress>sales@example.com</OwnerSmtpAddress></AlternativeMailbox>"), "{body}");
    assert!(!body.contains("quiet@example.com") && !body.contains("books@example.com"), "only FullAccess with automapping is listed: {body}");
    assert!(!body.contains("PublicFolderInformation"), "no public folder mailbox yet");
    // The alternative mailboxes come after the protocol blocks and inside <Account>.
    let i = |t: &str| body.find(t).unwrap_or_else(|| panic!("{t} missing in {body}"));
    assert!(i("<Protocol Type=\"mapiHttp\"") < i("<AlternativeMailbox>") && i("<AlternativeMailbox>") < i("</Account>"));

    s.public_account().await.unwrap();
    let body = post(vec![]).await;
    assert!(flat(&body).contains("<PublicFolderInformation><SmtpAddress>public-folders@exsrv.invalid</SmtpAddress></PublicFolderInformation></Account>"), "{body}");

    // The same information through GetUserSettings.
    let soap = r#"<?xml version="1.0"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:a="http://www.w3.org/2005/08/addressing" xmlns:ad="http://schemas.microsoft.com/exchange/2010/Autodiscover"><soap:Header><a:Action>http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings</a:Action><ad:RequestedServerVersion>Exchange2013</ad:RequestedServerVersion><a:To>https://mail.example.com/autodiscover/autodiscover.svc</a:To></soap:Header><soap:Body><ad:GetUserSettingsRequestMessage><ad:Request><ad:Users><ad:User><ad:Mailbox>bob@example.com</ad:Mailbox></ad:User></ad:Users><ad:RequestedSettings><ad:Setting>AlternateMailboxes</ad:Setting><ad:Setting>PublicFolderInformation</ad:Setting><ad:Setting>MapiHttpEnabled</ad:Setting></ad:RequestedSettings></ad:Request></ad:GetUserSettingsRequestMessage></soap:Body></soap:Envelope>"#;
    let (_, _, out) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[("Content-Type", "text/xml; charset=utf-8"), ("SOAPAction", "\"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings\"")], soap).await;
    assert!(out.contains("<SmtpAddress>sales@example.com</SmtpAddress>") && out.contains("<Name>PublicFolderInformation</Name><Value>public-folders@exsrv.invalid</Value>") && out.contains("<Name>MapiHttpEnabled</Name><Value>True</Value>"), "{out}");
}

/// Lab (Exchange SE 15.2.2562.57): what POX answers for recipients without a mailbox, and for addresses used as sent.
#[tokio::test]
async fn pox_recipient_kinds_and_literal_addresses() {
    use ex_store::NewGroup;
    let e = env().await;
    let s = &e.store;
    s.create_group(NewGroup { name: "sales".into(), address: Some("sales-dl@example.com".into()), display_name: "Sales".into(), ..Default::default() }).await.unwrap();
    s.create_group(NewGroup {
        name: "everyone".into(),
        address: Some("everyone@example.com".into()),
        display_name: "Everyone".into(),
        filter: Some("RecipientType -eq 'UserMailbox'".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    s.create_contact("partner@elsewhere.org", "Partner Person").await.unwrap();
    let auth = basic("bob", "pw");
    let ol = |who: &str| pox(OL_REQ, OL_RESP, who);
    let ms = |who: &str| pox(MS_REQ, MS_RESP, who);
    let post = |body: String| {
        let (e, auth) = (&e, auth.clone());
        async move { send(e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("X-MapiHttpCapability", "1")], &body).await.2 }
    };
    let flat = |b: &str| b.lines().map(str::trim).collect::<String>();

    // A group is not a mailbox: error 501 and the RecipientType as DebugData.
    let b = flat(&post(ol("sales-dl@example.com")).await);
    assert!(b.contains("<ErrorCode>501</ErrorCode><Message>Autodiscover cannot process the given e-mail address. Only mailboxes and contacts are allowed.</Message><DebugData>MailUniversalDistributionGroup</DebugData>"), "{b}");
    let b = flat(&post(ol("everyone@example.com")).await);
    assert!(b.contains("<ErrorCode>501</ErrorCode>") && b.contains("<DebugData>DynamicDistributionGroup</DebugData>"), "{b}");
    // A contact has an external address: the client is told to start over with it.
    let b = flat(&post(ol("partner@elsewhere.org")).await);
    assert!(b.contains(&format!("<Response xmlns=\"{OL_RESP}\"><Account><Action>redirectAddr</Action><RedirectAddr>partner@elsewhere.org</RedirectAddr></Account></Response>")), "{b}");

    // MobileSync: Status 9 for the group (with its name), a Redirect for the contact.
    let b = flat(&post(ms("sales-dl@example.com")).await);
    assert!(b.contains("<User><DisplayName>sales</DisplayName><EMailAddress>sales-dl@example.com</EMailAddress></User>"), "{b}");
    assert!(b.contains("<Status>9</Status><Message>The Autodiscover service can't process the given e-mail address. Only mailboxes and contacts can be used for Exchange ActiveSync.</Message><DebugData>MailUniversalDistributionGroup</DebugData>"), "{b}");
    let b = flat(&post(ms("partner@elsewhere.org")).await);
    assert!(b.contains("<User><DisplayName>Partner Person</DisplayName><EMailAddress>partner@elsewhere.org</EMailAddress></User><Action><Redirect>partner@elsewhere.org</Redirect></Action>"), "{b}");

    // The address is used as sent: padding or an smtp: prefix finds nothing; aliases and case do.
    for who in [" bob@example.com", "bob@example.com ", "smtp:bob@example.com", "SMTP:bob@example.com"] {
        let b = post(ol(who)).await;
        assert!(b.contains("<ErrorCode>500</ErrorCode>"), "{who:?}: {b}");
        let b = flat(&post(ms(who)).await);
        assert!(b.contains(&format!("<User><EMailAddress>{who}</EMailAddress></User>")) && b.contains("<Status>2</Status>"), "{who:?}: {b}");
    }
    for who in ["robert@example.com", "BOB@Example.COM"] {
        let b = post(ol(who)).await;
        assert!(b.contains("<AutoDiscoverSMTPAddress>bob@example.com</AutoDiscoverSMTPAddress>"), "{who}: {b}");
    }
    // A blank address is a bad request (600); a padded response schema names no provider (601).
    assert!(post(ol("   ")).await.contains("<ErrorCode>600</ErrorCode>"));
    let padded = pox(OL_REQ, &format!(" {OL_RESP} "), "bob@example.com");
    assert!(post(padded).await.contains("<ErrorCode>601</ErrorCode>"));
}

/// Lab: GetUserSettings for a contact, padded addresses, repeated settings, MessageID echo.
#[tokio::test]
async fn soap_redirect_address_literal_users_and_relates_to() {
    let e = env().await;
    e.store.create_contact("partner@elsewhere.org", "Partner Person").await.unwrap();
    let auth = basic("bob", "pw");
    let req = |users: &[&str], settings: &[&str], extra_header: &str| {
        let u: String = users.iter().map(|u| format!("<ad:User><ad:Mailbox>{u}</ad:Mailbox></ad:User>")).collect();
        let s: String = settings.iter().map(|s| format!("<ad:Setting>{s}</ad:Setting>")).collect();
        format!(r#"<?xml version="1.0"?><soap:Envelope xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/" xmlns:a="http://www.w3.org/2005/08/addressing" xmlns:ad="http://schemas.microsoft.com/exchange/2010/Autodiscover"><soap:Header><a:Action>http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings</a:Action>{extra_header}<ad:RequestedServerVersion>Exchange2013</ad:RequestedServerVersion></soap:Header><soap:Body><ad:GetUserSettingsRequestMessage><ad:Request><ad:Users>{u}</ad:Users><ad:RequestedSettings>{s}</ad:RequestedSettings></ad:Request></ad:GetUserSettingsRequestMessage></soap:Body></soap:Envelope>"#)
    };
    let call = |body: String| {
        let (e, auth) = (&e, auth.clone());
        async move {
            send(e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[("SOAPAction", "\"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings\"")], &body).await
        }
    };
    let (_, _, out) = call(req(&["partner@elsewhere.org"], &["UserDisplayName"], "")).await;
    assert!(out.contains("<ErrorCode>RedirectAddress</ErrorCode><ErrorMessage>Redirection address.</ErrorMessage><RedirectTarget>partner@elsewhere.org</RedirectTarget><UserSettingErrors/><UserSettings/>"), "{out}");
    let (_, _, out) = call(req(&[" bob@example.com "], &["UserDisplayName"], "")).await;
    assert!(out.contains("<ErrorCode>InvalidUser</ErrorCode><ErrorMessage>Invalid user ' bob@example.com ' specified. </ErrorMessage>"), "{out}");
    let (_, _, out) = call(req(&["bob@example.com"], &["UserDisplayName", "UserDisplayName"], "<a:MessageID>urn:uuid:11111111-2222-3333-4444-555555555555</a:MessageID>")).await;
    assert_eq!(out.matches("<Name>UserDisplayName</Name>").count(), 1, "{out}");
    assert!(out.contains("</h:ServerVersionInfo><a:RelatesTo>urn:uuid:11111111-2222-3333-4444-555555555555</a:RelatesTo></s:Header>"), "{out}");
    // A SOAPAction without a message Action is the empty action: a mismatch fault.
    let body = req(&["bob@example.com"], &["UserDisplayName"], "").replace("<a:Action>http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetUserSettings</a:Action>", "");
    let (s, _, out) = call(body).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(out.contains("The SOAP action specified on the message, '', does not match"), "{out}");
}

/// Lab: Enum.TryParse of the protocol, repeated query values, mail user redirect, IIS verb and path handling.
#[tokio::test]
async fn v2_protocol_enum_mail_user_and_verbs() {
    let e = env().await;
    e.store.create_contact_kind("cloud@elsewhere.org", "Cloud User", true).await.unwrap();
    let get = |uri: &str| {
        let uri = uri.to_owned();
        let e = &e;
        async move { send(e, Method::GET, &uri, None, &[], "").await }
    };
    let (_, _, b) = get("/autodiscover/autodiscover.json/v1.0/bob@example.com?Protocol=ActiveSync&Protocol=Ews").await;
    assert_eq!(b, r#"{"Protocol":"ActiveSync,Ews","Url":"https://mail.example.com"}"#, "or-ed enum values name no endpoint");
    let (_, _, b) = get("/autodiscover/autodiscover.json/v1.0/bob@example.com?Protocol=ews").await;
    assert!(b.contains("/EWS/Exchange.asmx"), "{b}");
    let (_, _, b) = get("/autodiscover/autodiscover.json/v1.0/bob@example.com?Protocol=1").await;
    assert!(b.contains("/Microsoft-Server-ActiveSync"), "numbers parse too: {b}");
    let (s, h, b) = get("/autodiscover/autodiscover.json/v1.0/cloud@elsewhere.org?Protocol=ActiveSync&RedirectCount=3").await;
    assert_eq!(s, StatusCode::FOUND);
    assert_eq!(h.get("location").unwrap(), "https://outlook.office365.com/autodiscover/autodiscover.json?Email=cloud%40elsewhere.org&Protocol=ActiveSync&RedirectCount=4");
    assert!(b.contains("&amp;RedirectCount=4"), "{b}");
    // IIS: `+` in the path is refused, other verbs find no handler, TRACE is not implemented.
    let (s, ..) = get("/autodiscover/autodiscover.json/v1.0/a+b@example.com?Protocol=Ews").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for (m, want) in [(Method::PUT, StatusCode::NOT_FOUND), (Method::HEAD, StatusCode::NOT_FOUND), (Method::TRACE, StatusCode::NOT_IMPLEMENTED)] {
        let (s, ..) = send(&e, m, "/autodiscover/autodiscover.json/v1.0/bob@example.com?Protocol=Ews", None, &[], "").await;
        assert_eq!(s, want);
    }
    // Anonymous probes of any other path are challenged (GET and HEAD with the endpoint flags); a caller's HEAD of
    // the static files is 200.
    let (s, h, _) = send(&e, Method::GET, "/autodiscover/web.config", None, &[], "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(h.get("x-soap-enabled").unwrap(), "True");
    let (s, h, _) = send(&e, Method::PUT, "/autodiscover/autodiscover.xml", None, &[], "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(h.get("x-caserrorcode").unwrap(), "UnauthenticatedRequest");
    let auth = basic("bob", "pw");
    let (s, h, _) = send(&e, Method::HEAD, "/autodiscover/autodiscover.xml", Some(&auth), &[], "").await;
    assert_eq!((s, h.get("content-type").unwrap().to_str().unwrap()), (StatusCode::OK, "text/xml"));
    let (s, ..) = send(&e, Method::PUT, "/autodiscover/autodiscover.svc", Some(&auth), &[], "").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _, b) = send(&e, Method::PUT, "/autodiscover/autodiscover.svc", None, &[], "").await;
    assert_eq!((s, b.as_str()), (StatusCode::BAD_REQUEST, "XmlException parsing Autodiscover request"));
    let (s, h, _) = send(&e, Method::GET, "/autodiscover/autodiscover.svc/x", Some(&auth), &[], "").await;
    assert_eq!((s, h.get("location").unwrap().to_str().unwrap()), (StatusCode::FOUND, "/autodiscover/autodiscover.svc/Services.wsdl"));
}

const OUTLOOK16: &str = "Microsoft Office/16.0 (Windows NT 10.0; Microsoft Outlook 16.0.17928; Pro)";

/// The child element names of every `<Protocol>` of the Account, in document order (Writer: 2 spaces per level).
fn protocol_blocks(body: &str) -> Vec<Vec<String>> {
    let mut blocks = Vec::new();
    for line in body.lines() {
        if line == "      <Protocol>" || line.starts_with("      <Protocol ") {
            blocks.push(Vec::new());
        } else if let Some(rest) = line.strip_prefix("        <")
            && !rest.starts_with('/')
            && let Some(b) = blocks.last_mut()
        {
            b.push(rest.split([' ', '>']).next().unwrap().to_owned());
        }
    }
    blocks
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

const ECP: [&str; 11] = [
    "EcpUrl", "EcpUrl-um", "EcpUrl-aggr", "EcpUrl-mt", "EcpUrl-ret", "EcpUrl-sms", "EcpUrl-photo", "EcpUrl-tm", "EcpUrl-tmCreating",
    "EcpUrl-tmEditing", "EcpUrl-extinstall",
];

/// The elements of each
/// Protocol block in Exchange's order, with the OWA and ECP links present because OWA is served.
#[tokio::test]
async fn pox_protocol_blocks_carry_the_owa_and_ecp_links() {
    let e = env_with(true).await;
    let auth = basic("bob@example.com", "pw");
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("User-Agent", OUTLOOK16)], &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    let blocks = protocol_blocks(&body);
    assert_eq!(blocks.len(), 5, "{body}");
    // ASUrl, EwsUrl, EmwsUrl, the ECP links, OOFUrl, OABUrl (when there is an offline address book), then the last.
    let build = |head: &[&str], last: &[&str]| -> Vec<String> {
        let mut v = names(head);
        v.extend(names(&["ASUrl", "EwsUrl", "EmwsUrl"]));
        v.extend(names(&ECP));
        v.push("OOFUrl".into());
        if body.contains("<OABUrl>") {
            v.push("OABUrl".into());
        }
        v.push("ServerExclusiveConnect".into());
        v.extend(names(last));
        v
    };
    // OUTLOOK16 can handle Negotiate (the external package), so the internal one is `Anonymous`.
    assert_eq!(blocks[0], build(&["Type", "Server", "ServerDN", "ServerVersion", "MdbDN", "PublicFolderServer", "AuthPackage"], &[]));
    assert_eq!(blocks[1], build(&["Type", "Server", "SSL", "AuthPackage"], &["EwsPartnerUrl"]));
    assert_eq!(blocks[2], names(&["Type", "Internal", "External"]));
    assert_eq!(blocks[3], build(&["Type", "Server", "SSL", "AuthPackage"], &[]));
    assert_eq!(blocks[3], blocks[4]);
    assert!(body.contains("<EcpUrl>https://mail.example.com/owa/</EcpUrl>"), "{body}");
    assert!(body.contains("<EcpUrl-um>?path=/options/callanswering</EcpUrl-um>"));
    assert!(body.contains("<EcpUrl-mt>options/ecp/PersonalSettings/DeliveryReport.aspx?rfr=olk&amp;exsvurl=1&amp;IsOWA=&lt;IsOWA&gt;&amp;MsgID=&lt;MsgID&gt;&amp;Mbx=&lt;Mbx&gt;&amp;realm=example.com</EcpUrl-mt>"), "{body}");
    assert!(body.contains("<EcpUrl-tm>options/ecp/?rfr=olk&amp;ftr=TeamMailbox&amp;exsvurl=1&amp;realm=example.com</EcpUrl-tm>"));
    // WEB: Internal and External, each with the OWA URL and the nested EWS pointer.
    assert!(
        body.contains(
            "      <Protocol>\n        <Type>WEB</Type>\n        <Internal>\n          <OWAUrl AuthenticationMethod=\"Basic, Fba\">https://mail.example.com/owa/</OWAUrl>\n          <Protocol>\n            <Type>EXCH</Type>\n            <ASUrl>https://mail.example.com/EWS/Exchange.asmx</ASUrl>\n          </Protocol>\n        </Internal>\n        <External>\n          <OWAUrl AuthenticationMethod=\"Basic, Fba\">https://mail.example.com/owa/</OWAUrl>\n          <Protocol>\n            <Type>EXPR</Type>"
        ),
        "{body}"
    );

    // MAPI/HTTP: mapiHttp, WEB, EXHTTP twice, and no EXCH or EXPR.
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("User-Agent", OUTLOOK16), ("X-MapiHttpCapability", "1")], &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    let blocks = protocol_blocks(&body);
    assert_eq!(blocks.len(), 4, "{body}");
    assert_eq!(blocks[0], names(&["MailStore", "AddressBook"]));
    assert_eq!(blocks[1], names(&["Type", "Internal", "External"]));
    assert_eq!(blocks[2][..4], names(&["Type", "Server", "SSL", "AuthPackage"])[..]);
    assert!(body.contains("<ConsumerMailbox>False</ConsumerMailbox>"));
}

/// Without `[owa] client_dir` there is no OWA virtual directory: WEB carries no Internal/External part and no ECP
/// link is offered.
#[tokio::test]
async fn pox_without_owa_has_a_bare_web_block() {
    let e = env().await;
    let auth = basic("bob@example.com", "pw");
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[("User-Agent", OUTLOOK16)], &pox(OL_REQ, OL_RESP, "bob@example.com")).await;
    assert!(body.contains("      <Protocol>\n        <Type>WEB</Type>\n      </Protocol>\n"), "{body}");
    assert!(!body.contains("EcpUrl") && !body.contains("OWAUrl"), "{body}");
    let blocks = protocol_blocks(&body);
    assert_eq!(blocks[1][..4], names(&["Type", "Server", "SSL", "AuthPackage"])[..]);
    assert_eq!(blocks[1].last().map(String::as_str), Some("EwsPartnerUrl"));
}

#[tokio::test]
async fn pox_client_capabilities() {
    let e = env_with(true).await;
    let auth = basic("bob@example.com", "pw");
    let ask = |ua: &'static str, extra: Option<(&'static str, &'static str)>| {
        let (e, auth) = (&e, &auth);
        async move {
            let mut h = vec![("User-Agent", ua)];
            h.extend(extra);
            send(e, Method::POST, "/autodiscover/autodiscover.xml", Some(auth), &h, &pox(OL_REQ, OL_RESP, "bob@example.com")).await.2
        }
    };
    // The pattern needs a build number: no match, so neither ConsumerMailbox nor EXHTTP.
    let b = ask("Microsoft Office/16.0 (Windows NT 10.0; Pipe)", None).await;
    assert!(!b.contains("ConsumerMailbox") && !b.contains("EXHTTP"), "{b}");
    for v in ["ExHttpInfo", "negotiate exhttpinfo", "2", "3", "Negotiate,ExHttpInfo"] {
        let b = ask("curl/8", Some(("X-ClientCanHandle", v))).await;
        assert!(b.contains("<Type>EXHTTP</Type>") && !b.contains("ConsumerMailbox"), "{v}: {b}");
    }
    for v in ["Negotiate", "ExHttpInfo,", "x", "1"] {
        let b = ask("curl/8", Some(("X-ClientCanHandle", v))).await;
        assert!(!b.contains("EXHTTP"), "{v}: {b}");
    }
    let b = ask("Microsoft Office/14.0 (Windows NT 6.1; Microsoft Outlook 14.0.7200; Pro)", None).await;
    assert!(b.contains("<EcpUrl-mt>") && !b.contains("EcpUrl-tm"), "{b}");
}

/// Exchange's code: the fragments, then the Internal and External Ecp URL dictionaries.
#[tokio::test]
async fn soap_owa_and_ecp_settings() {
    let e = env_with(true).await;
    let auth = basic("bob@example.com", "pw");
    let req = soap(
        Some("Exchange2013"),
        &["ExternalEcpPhotoUrl", "InternalWebClientUrls", "EcpDeliveryReportUrlFragment", "InternalEcpUrl", "EcpPhotoUrlFragment", "InternalEcpTeamMailboxUrl", "InternalEcpVoicemailUrl"],
        &["bob@example.com"],
    );
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[("User-Agent", OUTLOOK16)], &req).await;
    let order = [
        "<Name>EcpDeliveryReportUrlFragment</Name><Value>options/ecp/PersonalSettings/DeliveryReport.aspx?rfr=olk&amp;exsvurl=1&amp;IsOWA=&lt;IsOWA&gt;&amp;MsgID=&lt;MsgID&gt;&amp;Mbx=&lt;Mbx&gt;&amp;realm=example.com</Value>",
        "<Name>EcpPhotoUrlFragment</Name><Value>?path=/options/myaccount/action/photo</Value>",
        "<Name>InternalEcpUrl</Name><Value>https://mail.example.com/owa/</Value>",
        "<Name>InternalEcpTeamMailboxUrl</Name><Value>https://mail.example.com/owa/options/ecp/?rfr=olk&amp;ftr=TeamMailbox&amp;exsvurl=1&amp;realm=example.com</Value>",
        "<Name>InternalEcpVoicemailUrl</Name><Value>https://mail.example.com/owa/?path=/options/callanswering</Value>",
        "<Name>ExternalEcpPhotoUrl</Name><Value>https://mail.example.com/owa/?path=/options/myaccount/action/photo</Value>",
        "<Name>InternalWebClientUrls</Name><WebClientUrls><WebClientUrl><AuthenticationMethods>Basic, Fba</AuthenticationMethods><Url>https://mail.example.com/owa/</Url></WebClientUrl></WebClientUrls>",
    ];
    let mut at = 0;
    for needle in order {
        let i = body[at..].find(needle).unwrap_or_else(|| panic!("missing or out of order: {needle}\n{body}"));
        at += i;
    }
    // Without OWA none of them has a value.
    let e = env().await;
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[], &req).await;
    assert!(body.contains("<UserSettings/>"), "{body}");
}

/// A default install has
/// internal `Ntlm` and external `Negotiate` (`Ntlm` for a caller that cannot handle Negotiate); an `Anonymous`
/// internal mailbox server method appears when a package is `Negotiate`.
#[tokio::test]
async fn auth_packages_follow_the_caller() {
    let e = env().await;
    let auth = basic("bob@example.com", "pw");
    let ask = |ua: &'static str| {
        let (e, auth) = (&e, &auth);
        async move { send(e, Method::POST, "/autodiscover/autodiscover.xml", Some(auth), &[("User-Agent", ua)], &pox(OL_REQ, OL_RESP, "bob@example.com")).await.2 }
    };
    let packages = |body: &str| -> Vec<String> {
        body.lines().filter_map(|l| l.trim().strip_prefix("<AuthPackage>")?.strip_suffix("</AuthPackage>").map(str::to_owned)).collect()
    };
    // Outlook 16 on Windows 10: EXCH Anonymous, EXPR Negotiate, then the internal and external EXHTTP blocks.
    let b = ask(OUTLOOK16).await;
    assert_eq!(packages(&b), ["Anonymous", "Negotiate", "Ntlm", "Negotiate"], "{b}");
    // Windows Vista: no Negotiate, so Ntlm and no Anonymous.
    let b = ask("Microsoft Office/16.0 (Windows NT 6.0; Microsoft Outlook 16.0.17928; Pro)").await;
    assert_eq!(packages(&b), ["Ntlm", "Ntlm", "Ntlm"], "{b}");
    // Outlook 2010 before the build that knows Negotiate: NegoEx.
    let b = ask("Microsoft Office/14.0 (Windows NT 6.1; Microsoft Outlook 14.0.4760; Pro)").await;
    assert_eq!(packages(&b), ["Nego2", "Ntlm", "Nego2"], "{b}");

    // SOAP: the same values as settings; the internal mailbox server method only when a package is Negotiate.
    let req = soap(
        Some("Exchange2013"),
        &["ExternalMailboxServerAuthenticationMethods", "InternalRpcHttpAuthenticationMethod", "InternalMailboxServerAuthenticationMethods", "InternalRpcHttpServer", "ExternalMailboxServerRequiresSSL", "InternalRpcHttpConnectivityRequiresSsl", "PublicFolderServer", "ExchangeRpcUrl"],
        &["bob@example.com"],
    );
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[("User-Agent", OUTLOOK16)], &req).await;
    let order = [
        "<Name>InternalRpcHttpServer</Name><Value>mail.example.com</Value>",
        "<Name>InternalRpcHttpConnectivityRequiresSsl</Name><Value>On</Value>",
        "<Name>InternalRpcHttpAuthenticationMethod</Name><Value>Ntlm</Value>",
        "<Name>ExternalMailboxServerRequiresSSL</Name><Value>On</Value>",
        "<Name>ExternalMailboxServerAuthenticationMethods</Name><Value>Negotiate</Value>",
        "<Name>PublicFolderServer</Name><Value>mail.example.com</Value>",
        "<Name>InternalMailboxServerAuthenticationMethods</Name><Value>Anonymous</Value>",
    ];
    let mut at = 0;
    for needle in order {
        at += body[at..].find(needle).unwrap_or_else(|| panic!("missing or out of order: {needle}\n{body}"));
    }
    assert!(!body.contains("ExchangeRpcUrl</Name>"), "{body}");
    let (_, _, body) = send(&e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &[("User-Agent", "curl/8")], &req).await;
    assert!(body.contains("<Name>ExternalMailboxServerAuthenticationMethods</Name><Value>Ntlm</Value>"), "{body}");
    assert!(!body.contains("InternalMailboxServerAuthenticationMethods</Name>"), "{body}");
}

#[tokio::test]
async fn blank_schema_blank_v2_address_and_domain_settings_rules() {
    let e = env().await;
    let auth = basic("bob", "pw");
    let (_, _, b) = send(&e, Method::POST, "/autodiscover/autodiscover.xml", Some(&auth), &[], &pox(OL_REQ, "", "bob@example.com")).await;
    assert!(b.contains("<ErrorCode>600</ErrorCode>"), "{b}");

    // A blank address is a missing parameter, not an invalid user id; RedirectCount accepts what uint.TryParse does.
    let (s, _, b) = send(&e, Method::GET, "/autodiscover/autodiscover.json?Email=%20&Protocol=Ews", None, &[], "").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(b.contains("MandatoryParameterMissing"), "{b}");
    let (s, ..) = send(&e, Method::GET, "/autodiscover/autodiscover.json?Email=bob@example.com&Protocol=Ews&RedirectCount=%2010", None, &[], "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, ..) = send(&e, Method::GET, "/autodiscover/autodiscover.json?Email=bob@example.com&Protocol=Ews&RedirectCount=%2B10", None, &[], "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, ..) = send(&e, Method::GET, "/autodiscover/autodiscover.json?Email=bob@example.com&Protocol=Ews&RedirectCount=-5", None, &[], "").await;
    assert_eq!(s, StatusCode::OK);

    let domain = |settings: &[&str], domains: usize| {
        let s: String = settings.iter().map(|s| format!("<a:Setting>{s}</a:Setting>")).collect();
        let d: String = (0..domains).map(|i| format!("<a:Domain>d{i}.example.com</a:Domain>")).collect();
        format!(r#"<soap:Envelope xmlns:a="http://schemas.microsoft.com/exchange/2010/Autodiscover" xmlns:wsa="http://www.w3.org/2005/08/addressing" xmlns:soap="http://schemas.xmlsoap.org/soap/envelope/"><soap:Header><a:RequestedServerVersion>Exchange2013</a:RequestedServerVersion><wsa:Action>http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetDomainSettings</wsa:Action></soap:Header><soap:Body><a:GetDomainSettingsRequestMessage><a:Request><a:Domains>{d}</a:Domains><a:RequestedSettings>{s}</a:RequestedSettings></a:Request></a:GetDomainSettingsRequestMessage></soap:Body></soap:Envelope>"#)
    };
    let hdr = [("SOAPAction", "\"http://schemas.microsoft.com/exchange/2010/Autodiscover/Autodiscover/GetDomainSettings\"")];
    let post = |body: String| {
        let (e, auth) = (&e, auth.clone());
        async move { send(e, Method::POST, "/autodiscover/autodiscover.svc", Some(&auth), &hdr, &body).await.2 }
    };
    // ExternalEwsVersion alone: invalid request; both settings come in the code's order, once each.
    let b = post(domain(&["ExternalEwsVersion"], 1)).await;
    assert!(b.contains("<ErrorCode>InvalidRequest</ErrorCode><ErrorMessage>Invalid Request</ErrorMessage>"), "{b}");
    let b = post(domain(&["ExternalEwsVersion", "ExternalEwsUrl", "ExternalEwsUrl"], 1)).await;
    assert_eq!(b.matches("<Name>ExternalEwsUrl</Name>").count(), 1, "{b}");
    assert!(b.find("<Name>ExternalEwsUrl</Name>").unwrap() < b.find("<Name>ExternalEwsVersion</Name>").unwrap(), "{b}");
    let b = post(domain(&["ExternalEwsUrl"], 21)).await;
    assert!(b.contains("GetDomainSettings only allows up to 20 domains to be specified per request."), "{b}");
}
