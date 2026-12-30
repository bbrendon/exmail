//! The AD FS claims sign-in through the OWA handler: a test identity provider (a generated RSA signing certificate) posts
//! hand-built, hand-canonicalized, signed WS-Trust responses.

use super::*;
use crate::session;
use aws_lc_rs::{digest, rand, rsa, signature};
use base64::Engine as _;
use ex_store::{AdfsConfig, OwaVdirAuth};

const ISSUER: &str = "https://adfs.example.test/adfs/ls/";
const AUDIENCE: &str = "https://mail.example.test/owa/";

fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// A signing identity of the test identity provider.
struct Idp {
    key: rsa::KeyPair,
    cert_der: Vec<u8>,
}

impl Idp {
    fn new() -> Idp {
        let kp = rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048).unwrap();
        let params = rcgen::CertificateParams::new(vec!["adfs.example.test".into()]).unwrap();
        let cert = params.self_signed(&kp).unwrap();
        let key = rsa::KeyPair::from_pkcs8(&kp.serialize_der()).unwrap();
        Idp { key, cert_der: cert.der().to_vec() }
    }
    fn thumbprint(&self) -> String {
        digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &self.cert_der).as_ref().iter().map(|b| format!("{b:02X}")).collect()
    }
    fn sign(&self, msg: &[u8]) -> Vec<u8> {
        let mut sig = vec![0u8; self.key.public_modulus_len()];
        self.key.sign(&signature::RSA_PKCS1_SHA256, &rand::SystemRandom::new(), msg, &mut sig).unwrap();
        sig
    }
}

fn iso(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0).unwrap().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[derive(Clone)]
struct Token {
    audience: String,
    issued: i64,
    not_before: i64,
    not_after: i64,
    upn: Option<String>,
    extra_attrs: String,
}

impl Token {
    fn ok() -> Token {
        let now = session::now() as i64;
        Token { audience: AUDIENCE.into(), issued: now, not_before: now - 10, not_after: now + 3600, upn: Some("alice@example.test".into()), extra_attrs: String::new() }
    }
    /// The assertion in exclusive canonical form (attributes sorted, empty elements expanded), without a signature.
    fn assertion(&self, signature: &str) -> String {
        let upn = self.upn.as_ref().map(|u| format!("<saml:Attribute AttributeName=\"upn\" AttributeNamespace=\"http://schemas.xmlsoap.org/ws/2005/05/identity/claims\"><saml:AttributeValue>{u}</saml:AttributeValue></saml:Attribute>")).unwrap_or_default();
        format!(
            "<saml:Assertion xmlns:saml=\"urn:oasis:names:tc:SAML:1.0:assertion\" AssertionID=\"_a1\" IssueInstant=\"{}\" Issuer=\"http://adfs.example.test/adfs/services/trust\" MajorVersion=\"1\" MinorVersion=\"1\">{signature}<saml:Conditions NotBefore=\"{}\" NotOnOrAfter=\"{}\"><saml:AudienceRestrictionCondition><saml:Audience>{}</saml:Audience></saml:AudienceRestrictionCondition></saml:Conditions><saml:AttributeStatement><saml:Subject><saml:NameIdentifier>x</saml:NameIdentifier></saml:Subject>{upn}{}</saml:AttributeStatement></saml:Assertion>",
            iso(self.issued),
            iso(self.not_before),
            iso(self.not_after),
            self.audience,
            self.extra_attrs
        )
    }
}

const ALG_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const ALG_ENV: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";

/// The signed assertion: `ds:Signature` as the first child, `SignedInfo` written in its own canonical form.
fn signed_assertion(t: &Token, idp: &Idp) -> String {
    let digest_value = b64(digest::digest(&digest::SHA256, t.assertion("").as_bytes()).as_ref());
    let si_body = format!(
        "<ds:CanonicalizationMethod Algorithm=\"{ALG_C14N}\"></ds:CanonicalizationMethod><ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#rsa-sha256\"></ds:SignatureMethod><ds:Reference URI=\"#_a1\"><ds:Transforms><ds:Transform Algorithm=\"{ALG_ENV}\"></ds:Transform><ds:Transform Algorithm=\"{ALG_C14N}\"></ds:Transform></ds:Transforms><ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"></ds:DigestMethod><ds:DigestValue>{digest_value}</ds:DigestValue></ds:Reference>"
    );
    let canonical_si = format!("<ds:SignedInfo xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\">{si_body}</ds:SignedInfo>");
    let sig = b64(&idp.sign(canonical_si.as_bytes()));
    let sig_el = format!(
        "<ds:Signature xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\"><ds:SignedInfo>{si_body}</ds:SignedInfo><ds:SignatureValue>{sig}</ds:SignatureValue><ds:KeyInfo><ds:X509Data><ds:X509Certificate>{}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></ds:Signature>",
        b64(&idp.cert_der)
    );
    t.assertion(&sig_el)
}

fn rstr(assertion: &str) -> String {
    format!(
        "<t:RequestSecurityTokenResponse xmlns:t=\"http://schemas.xmlsoap.org/ws/2005/02/trust\"><t:Lifetime><wsu:Created xmlns:wsu=\"http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd\">2026-01-01T00:00:00Z</wsu:Created></t:Lifetime><t:RequestedSecurityToken>{assertion}</t:RequestedSecurityToken><t:TokenType>urn:oasis:names:tc:SAML:1.0:assertion</t:TokenType></t:RequestSecurityTokenResponse>"
    )
}

fn urlenc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn setup(idp: &Idp) -> Env {
    let e = env().await;
    e.state
        .store
        .set_adfs_config(&AdfsConfig {
            issuer: Some(ISSUER.into()),
            audience_uris: vec![AUDIENCE.into()],
            sign_thumbprints: vec![idp.thumbprint()],
            encrypt_thumbprint: None,
        })
        .await
        .unwrap();
    e.state.store.set_owa_vdir_auth(&OwaVdirAuth { adfs: Some(true), ..Default::default() }).await.unwrap();
    e
}

/// Posts a response the way the identity provider's page does.
async fn post_signin(e: &Env, wresult: &str, referer: &str) -> Resp {
    let body = format!("wa=wsignin1.0&wresult={}&wctx={}", urlenc(wresult), urlenc("rm=0&id=passive&ru=%2fowa%2f%3fpath%3d%2fmail"));
    send(e, "POST", "/owa/", &[("content-type", FORM), ("referer", referer)], &body).await
}

fn assert_error(r: &Resp, msg: &str, detail: &str) {
    assert_eq!(r.status, StatusCode::FOUND, "{}", r.body);
    assert_eq!(r.header("location"), format!("https://mail.example.test/owa/auth/errorfe.aspx?msg={msg}"));
    assert!(r.header("x-adfserror").contains(detail), "X-AdfsError: {}", r.header("x-adfserror"));
    assert!(r.cookies().iter().all(|(k, _)| !k.starts_with("cadata") && k != "FedAuth"), "no session on an error");
}

#[tokio::test]
async fn unauthenticated_requests_are_sent_to_the_identity_provider() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let r = send(&e, "GET", "/owa/?path=/mail", &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    let loc = r.header("location").to_owned();
    // wa, wtrealm, wctx (rm, id, ru; encoded twice), wct: the order and the encoding of WIF's CreateSignInRequest.
    let prefix = format!("{ISSUER}?wa=wsignin1.0&wtrealm=https%3a%2f%2fmail.example.test%2fowa%2f&wctx=rm%3d0%26id%3dpassive%26ru%3d%252fowa%252f%253fpath%253d%252fmail&wct=");
    assert!(loc.starts_with(&prefix), "{loc}");
    let wct = loc[prefix.len()..].replace("%3a", ":");
    assert!(wct.len() == 20 && wct.ends_with('Z') && wct.as_bytes()[10] == b'T', "{wct}");
    // `/owa` is sent to `/owa/`; AJAX, POST and oeh requests get 440.
    let r = send(&e, "GET", "/owa", &[], "").await;
    assert_eq!(r.header("location"), "https://mail.example.test/owa/");
    assert_eq!(send(&e, "GET", "/owa/", &[("x-requested-with", "XMLHttpRequest")], "").await.status.as_u16(), 440);
    assert_eq!(send(&e, "POST", "/owa/service.svc", &[], "{}").await.status.as_u16(), 440);
    assert_eq!(send(&e, "GET", "/owa/ev.owa?oeh=1&ae=x", &[], "").await.status.as_u16(), 440);
    // The forms logon is still there for `cross=0` (HasOtherAuthenticationMethod).
    let r = send(&e, "GET", "/owa/?cross=0", &[], "").await;
    assert!(r.header("location").contains("/owa/auth/logon.aspx"), "{}", r.header("location"));
}

#[tokio::test]
async fn a_signed_response_signs_the_user_in() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let r = post_signin(&e, &rstr(&signed_assertion(&Token::ok(), &idp)), &format!("{ISSUER}?wa=x")).await;
    assert_eq!(r.status, StatusCode::FOUND, "{} / {}", r.body, r.header("x-adfserror"));
    assert_eq!(r.header("location"), "https://mail.example.test/owa/?path=/mail");
    let cookies = r.cookies();
    for n in ["FedAuth", "TimeWindow", "TimeWindowKey", "TimeWindowIV", "TimeWindowSig", "cadata", "cadataTTL", "cadataSig"] {
        assert!(cookies.iter().any(|(k, _)| k == n), "{n} missing: {cookies:?}");
    }
    for h in r.headers.get_all(header::SET_COOKIE) {
        let c = h.to_str().unwrap();
        assert!(c.contains("; path=/") && c.contains("secure") && c.contains("HttpOnly") && !c.to_ascii_lowercase().contains("expires"), "{c}");
    }
    let ck = cookie_header(&cookies);
    let page = send(&e, "GET", "/owa/", &[("cookie", &ck)], "").await;
    assert_eq!(page.status, StatusCode::OK);
    // A user action renews the time window; a background request does not.
    assert!(page.cookies().iter().any(|(k, _)| k == "TimeWindow"));
    let ping = send(&e, "GET", "/owa/ping.owa", &[("cookie", &ck)], "").await;
    assert!(ping.cookies().iter().all(|(k, _)| k != "TimeWindow"));
    // Another response may come with the SHA-1 digest and key of a second certificate in KeyInfo.
    // Logoff: cookies go, the browser goes to the issuer.
    let off = send(&e, "GET", "/owa/logoff.owa", &[("cookie", &ck)], "").await;
    assert_eq!(off.header("location"), format!("{ISSUER}?wa=wsignout1.0"));
    assert!(off.headers.get_all(header::SET_COOKIE).iter().any(|h| h.to_str().unwrap().starts_with("TimeWindow=;")));
}

#[tokio::test]
async fn bad_assertions_are_refused_with_the_error_page() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let referer = format!("{ISSUER}?wa=x");
    let bad = "WrongAudienceUriOrBadSigningCert";
    // Wrong audience.
    let t = Token { audience: "https://other.example.test/owa/".into(), ..Token::ok() };
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&t, &idp)), &referer).await, bad, "ID1038");
    // Expired (NotOnOrAfter beyond the clock skew) and not yet valid.
    let now = session::now() as i64;
    let t = Token { not_before: now - 7200, not_after: now - 3600, ..Token::ok() };
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&t, &idp)), &referer).await, bad, "ID4223");
    let t = Token { not_before: now + 3600, not_after: now + 7200, ..Token::ok() };
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&t, &idp)), &referer).await, bad, "ID4222");
    // Signed by a certificate that is not configured.
    let other = Idp::new();
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&Token::ok(), &other)), &referer).await, bad, "not recognized");
    // Tampered after signing: another user's address.
    let good = signed_assertion(&Token::ok(), &idp);
    let forged = good.replace("alice@example.test", "bob@example.test");
    assert_ne!(good, forged);
    assert_error(&post_signin(&e, &rstr(&forged), &referer).await, bad, "digest");
    // A broken signature value (digest fine).
    let sv_start = good.find("<ds:SignatureValue>").unwrap() + 19;
    let mut broken = good.clone();
    broken.replace_range(sv_start..sv_start + 4, "AAAA");
    assert_error(&post_signin(&e, &rstr(&broken), &referer).await, bad, "signature verification failed");
    // Signature wrapping: a second, unsigned assertion for another user next to the signed one; and the signed one hidden in
    // an element the reader does not look at.
    let evil = Token { upn: Some("bob@example.test".into()), ..Token::ok() }.assertion("").replace("\"_a1\"", "\"_a2\"");
    let wrapped = format!("<t:RequestSecurityTokenResponse xmlns:t=\"http://schemas.xmlsoap.org/ws/2005/02/trust\"><t:RequestedSecurityToken>{evil}</t:RequestedSecurityToken><t:Other>{good}</t:Other></t:RequestSecurityTokenResponse>");
    assert_error(&post_signin(&e, &wrapped, &referer).await, bad, "more than one assertion");
    let wrapped = format!("<t:RequestSecurityTokenResponse xmlns:t=\"http://schemas.xmlsoap.org/ws/2005/02/trust\"><t:RequestedSecurityToken>{evil}</t:RequestedSecurityToken></t:RequestSecurityTokenResponse>");
    assert_error(&post_signin(&e, &wrapped, &referer).await, bad, "exactly one signature");
    // Same ID twice.
    let dup = good.replacen("<saml:Conditions ", "<saml:Conditions Id=\"_a1\" ", 1);
    assert_error(&post_signin(&e, &rstr(&dup), &referer).await, bad, "duplicate ID");
    // XML that must not be read at all.
    assert_error(&post_signin(&e, "<!DOCTYPE a [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><a>&x;</a>", &referer).await, bad, "DOCTYPE");
    assert_error(&post_signin(&e, "not xml", &referer).await, bad, "wresult");
    // The signature of a SHA-1 only world: an unsupported algorithm.
    let alg = good.replace("xmldsig-more#rsa-sha256", "xmldsig-more#rsa-md5");
    assert_error(&post_signin(&e, &rstr(&alg), &referer).await, bad, "unsupported signature algorithm");
}

#[tokio::test]
async fn claims_decide_the_user() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let referer = ISSUER;
    // No upn claim.
    let t = Token { upn: None, ..Token::ok() };
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&t, &idp)), referer).await, "UpnClaimMissing", "No UPN claim was found.");
    // upn twice; primarysid twice.
    let t = Token { extra_attrs: "<saml:Attribute AttributeName=\"upn\" AttributeNamespace=\"http://schemas.xmlsoap.org/ws/2005/05/identity/claims\"><saml:AttributeValue>x@example.test</saml:AttributeValue></saml:Attribute>".to_owned(), ..Token::ok() };
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&t, &idp)), referer).await, "DuplicateClaims", "UPN claim sent multiple times");
    let sid = "<saml:Attribute AttributeName=\"primarysid\" AttributeNamespace=\"http://schemas.microsoft.com/ws/2008/06/identity/claims\"><saml:AttributeValue>S-1-5-21-1</saml:AttributeValue></saml:Attribute>";
    let t = Token { extra_attrs: format!("{sid}{sid}"), ..Token::ok() };
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&t, &idp)), referer).await, "DuplicateClaims", "Primary SID");
    // A SID alone does not pick the user: the UPN does.
    let t = Token { extra_attrs: sid.to_owned(), upn: Some("bob@example.test".into()), ..Token::ok() };
    let r = post_signin(&e, &rstr(&signed_assertion(&t, &idp)), referer).await;
    assert_eq!(r.status, StatusCode::FOUND);
    let ck = cookie_header(&r.cookies());
    let acct = e.state.store.account_by_address("bob@example.test").await.unwrap().unwrap();
    let s = session::parse(&r.key_for(&e), &r.cookie_value("cadata"), &r.cookie_value("cadataTTL"), &r.cookie_value("cadataSig")).unwrap();
    assert_eq!((s.account_id, s.flags & session::FLAG_ADFS), (acct.id, session::FLAG_ADFS));
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &ck)], "").await.status, StatusCode::OK);
    // Not an address, and an address of nobody.
    let t = Token { upn: Some("not an address".into()), ..Token::ok() };
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&t, &idp)), referer).await, "InvalidUpn", "not a valid SMTP address");
    let t = Token { upn: Some("nobody@example.test".into()), ..Token::ok() };
    assert_error(&post_signin(&e, &rstr(&signed_assertion(&t, &idp)), referer).await, "AccessDenied", "nobody@example.test");
}

impl Resp {
    fn cookie_value(&self, n: &str) -> String {
        self.cookies().into_iter().find(|(k, _)| k == n).map(|(_, v)| v).unwrap_or_default()
    }
    fn key_for(&self, e: &Env) -> Vec<u8> {
        session::key(&e.state.config.data_dir)
    }
}

#[tokio::test]
async fn only_a_response_from_the_issuer_counts_and_off_means_off() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let signed = rstr(&signed_assertion(&Token::ok(), &idp));
    // Referrer of another site, or none: not a sign-in response; the POST is an unauthenticated request (440).
    for referer in [Some("https://evil.example/x"), None] {
        let body = format!("wa=wsignin1.0&wresult={}&wctx=", urlenc(&signed));
        let mut h = vec![("content-type", FORM)];
        if let Some(r) = referer {
            h.push(("referer", r));
        }
        let r = send(&e, "POST", "/owa/", &h, &body).await;
        assert_eq!(r.status.as_u16(), 440, "{referer:?}");
        assert!(r.cookies().iter().all(|(k, _)| k != "cadata"));
    }
    // An origin-only referrer (a page that hides the path) is accepted, as `IsSignInResponse` does.
    let r = post_signin(&e, &signed, "https://adfs.example.test/").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.cookies().iter().any(|(k, _)| k == "cadata"), "{:?} {}", r.cookies(), r.header("x-adfserror"));
    // A return URL outside the application is refused (ID3206), not followed.
    let body = format!("wa=wsignin1.0&wresult={}&wctx={}", urlenc(&signed), urlenc("rm=0&id=passive&ru=https%3a%2f%2fevil.example%2f"));
    let r = send(&e, "POST", "/owa/", &[("content-type", FORM), ("referer", ISSUER)], &body).await;
    assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR);
    // ADFS switched off: the response is not read and the logon form is the way in again.
    e.state.store.set_owa_vdir_auth(&OwaVdirAuth { adfs: Some(false), ..Default::default() }).await.unwrap();
    let r = post_signin(&e, &signed, ISSUER).await;
    assert_eq!(r.status.as_u16(), 440);
    let r = send(&e, "GET", "/owa/", &[], "").await;
    assert!(r.header("location").contains("/owa/auth/logon.aspx"));
    // Incomplete configuration keeps it off as well (fail closed).
    e.state.store.set_owa_vdir_auth(&OwaVdirAuth { adfs: Some(true), ..Default::default() }).await.unwrap();
    e.state.store.set_adfs_config(&AdfsConfig { issuer: Some(ISSUER.into()), ..Default::default() }).await.unwrap();
    assert!(send(&e, "GET", "/owa/", &[], "").await.header("location").contains("/owa/auth/logon.aspx"));
}

#[tokio::test]
async fn closing_forms_and_basic_leaves_only_the_identity_provider() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let off = OwaVdirAuth { adfs: Some(true), forms: Some(false), basic: Some(false), windows: Some(false), oauth: None };
    // Before: a password gets in two ways.
    assert_eq!(send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], "destination=%2Fowa%2F&flags=4&username=alice%40example.test&password=secret&forcedownlevel=0").await.status, StatusCode::FOUND);
    let b = basic("alice@example.test", PW);
    assert_eq!(send(&e, "GET", "/owa/", &[("authorization", &b)], "").await.status, StatusCode::OK);
    e.state.store.set_owa_vdir_auth(&off).await.unwrap();
    // After: no forms logon, no Basic; the request goes to the identity provider.
    let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], "destination=%2Fowa%2F&flags=4&username=alice%40example.test&password=secret&forcedownlevel=0").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.cookies().is_empty());
    let r = send(&e, "GET", "/owa/", &[("authorization", &b)], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").starts_with(ISSUER), "{}", r.header("location"));
    // A session of the sign-in keeps working.
    let r = post_signin(&e, &rstr(&signed_assertion(&Token::ok(), &idp)), ISSUER).await;
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &cookie_header(&r.cookies()))], "").await.status, StatusCode::OK);
}

#[tokio::test]
async fn the_time_window_ends_the_session() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    // The password tag of alice is computed from her stored hash.
    let hash = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let key = session::key(&e.state.config.data_dir);
    let mk = |logon_ago: i64, activity_ago: i64| {
        let now = session::now() as i64;
        let mut c: Vec<(String, String)> = session::issue(&key, hash.id, &session::password_tag(hash.password_hash.as_deref()), session::FLAG_ADFS, 36000).into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        let tw = session::seal(&key, "TimeWindow", &format!("{}|{}", now - logon_ago, now - activity_ago));
        c.push(("TimeWindowSig".into(), session::mac(&key, "TimeWindowSig", &tw)));
        c.push(("TimeWindow".into(), tw));
        c.push(("TimeWindowKey".into(), "AAAA".into()));
        c.push(("TimeWindowIV".into(), "AAAA".into()));
        cookie_header(&c)
    };
    // Inside both windows.
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &mk(3600, 600))], "").await.status, StatusCode::OK);
    // Signed in 23 hours ago: back to the identity provider with a fresh sign-in, cookies deleted.
    let r = send(&e, "GET", "/owa/", &[("cookie", &mk(23 * 3600 + 5, 5))], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").starts_with(ISSUER) && r.header("location").contains("&wfresh=0&wctx="), "{}", r.header("location"));
    assert!(r.headers.get_all(header::SET_COOKIE).iter().any(|h| h.to_str().unwrap().starts_with("TimeWindow=;")));
    // Idle for the 6 hours of the activity timeout: the same; AJAX gets 440.
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &mk(7 * 3600, 6 * 3600 + 5))], "").await.status, StatusCode::FOUND);
    assert_eq!(send(&e, "POST", "/owa/service.svc", &[("cookie", &mk(7 * 3600, 6 * 3600 + 5))], "{}").await.status.as_u16(), 440);
    // With the activity timeout disabled only the 23 hours count.
    e.state.store.set_activity_timeout(Some(true), None).await.unwrap();
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &mk(7 * 3600, 6 * 3600 + 5))], "").await.status, StatusCode::OK);
    // Altered or missing time window cookies.
    let ck = mk(10, 10).replace("TimeWindowSig=", "TimeWindowSig=x");
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &ck)], "").await.status, StatusCode::FOUND);
    let no_tw: String = mk(10, 10).split("; ").filter(|c| !c.starts_with("TimeWindow")).collect::<Vec<_>>().join("; ");
    let r = send(&e, "GET", "/owa/", &[("cookie", &no_tw)], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").starts_with(ISSUER));
}

#[tokio::test]
async fn sign_out_cleanup_deletes_the_session() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let r = send(&e, "GET", "/owa/?wa=wsignoutcleanup1.0", &[], "").await;
    assert_eq!(r.header("content-type"), "image/gif");
    assert_eq!(&r.body.as_bytes()[..3], b"GIF");
    let r = send(&e, "GET", "/owa/?wa=wsignoutcleanup1.0&wreply=https%3a%2f%2fadfs.example.test%2fadfs%2fls%2f%3fwa%3dwsignoutcleanup1.0", &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(r.header("location"), "https://adfs.example.test/adfs/ls/?wa=wsignoutcleanup1.0");
    let r = send(&e, "GET", "/owa/?wa=wsignoutcleanup1.0&wreply=https%3a%2f%2fevil.example%2f", &[], "").await;
    assert_eq!(r.header("location"), ISSUER);
}

#[tokio::test]
async fn without_adfs_nothing_changes() {
    let e = env().await;
    // The ADFS cookie names mean nothing without the feature, and the forms logon works as before.
    let r = send(&e, "GET", "/owa/", &[("cookie", "TimeWindow=x")], "").await;
    assert!(r.header("location").contains("/owa/auth/logon.aspx"));
    let r = send(&e, "GET", "/owa/?wa=wsignoutcleanup1.0", &[], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    let ck = logon(&e, "alice@example.test", PW, "4").await;
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &ck)], "").await.status, StatusCode::OK);
}

/// A response signed by a different implementation (lxml's canonicalizer and `cryptography`, see the fixture): namespaces
/// inherited from the response, unsorted attributes, an unused namespace, `ds:` prefix, `InclusiveNamespaces`, SAML 2.0.
#[test]
fn a_response_signed_by_another_implementation_verifies() {
    let xml = include_str!("fixtures/saml2_lxml.xml");
    let thumb = include_str!("fixtures/saml2_lxml.thumbprint").trim().to_owned();
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-07T10:10:00Z").unwrap().timestamp();
    let doc = crate::xmlsig::Doc::parse(xml.as_bytes()).unwrap();
    crate::xmlsig::check_unique_ids(&doc).unwrap();
    let (a, id) = crate::saml::find_assertion(&doc).unwrap();
    let v = crate::xmlsig::verify_enveloped(&doc, a, &id, &[thumb.to_lowercase()], now).unwrap();
    assert_eq!(v.thumbprint, thumb);
    let t = crate::saml::read_and_validate(&v.canonical, &[AUDIENCE.to_owned()], now).unwrap();
    assert!(t.claims.contains(&("http://schemas.xmlsoap.org/ws/2005/05/identity/claims/upn".into(), "alice@example.test".into())));
    // The key is only the pinned one, and an altered byte anywhere in the assertion breaks the digest.
    assert!(crate::xmlsig::verify_enveloped(&doc, a, &id, &["00".repeat(20)], now).is_err());
    let altered = xml.replace("S-1-5-21-1-513", "S-1-5-21-1-512");
    let doc = crate::xmlsig::Doc::parse(altered.as_bytes()).unwrap();
    let (a, id) = crate::saml::find_assertion(&doc).unwrap();
    // The key and its signature come first: without them the assertion is not even digested.
    let untrusted = crate::xmlsig::verify_enveloped(&doc, a, &id, &["00".repeat(20)], now).unwrap_err().0;
    assert!(!untrusted.contains("digest"), "{untrusted}");
    assert!(crate::xmlsig::verify_enveloped(&doc, a, &id, std::slice::from_ref(&thumb), now).unwrap_err().0.contains("digest"));
    // A long `PrefixList` is refused, not looked up for every element.
    let many: Vec<String> = (0..5000).map(|i| format!("p{i}")).collect();
    let long = xml.replace("PrefixList=\"xsi xs\"", &format!("PrefixList=\"{}\"", many.join(" ")));
    assert_ne!(long, xml);
    let doc = crate::xmlsig::Doc::parse(long.as_bytes()).unwrap();
    let (a, id) = crate::saml::find_assertion(&doc).unwrap();
    assert!(crate::xmlsig::verify_enveloped(&doc, a, &id, &[thumb], now).unwrap_err().0.contains("too many prefixes"));
    // Outside the validity of the assertion.
    assert!(crate::saml::read_and_validate(&v.canonical, &[AUDIENCE.to_owned()], now + 7200).unwrap_err().0.contains("ID4148"));
}

// ------------------------------------------------------------------------------------------------------------------
// Security review: attacks on the XML reader, the canonicalization, the signature and the session.

use crate::{saml, xmlsig};

/// How a test signs: every part of the `Signature` can be bent.
struct Opts<'a> {
    signer: &'a Idp,
    uri: String,
    c14n: String,
    transforms: Vec<String>,
    sig_alg: String,
    dig_alg: String,
    /// Replaces the computed digest / signature value (base64 text).
    digest: Option<String>,
    sig_value: Option<String>,
    /// Replaces the whole `KeyInfo` element (`None`: `cert`).
    key_info: Option<String>,
    cert: Vec<u8>,
}

impl<'a> Opts<'a> {
    fn ok(signer: &'a Idp) -> Opts<'a> {
        Opts {
            signer,
            uri: "#_a1".into(),
            c14n: ALG_C14N.into(),
            transforms: vec![ALG_ENV.into(), ALG_C14N.into()],
            sig_alg: "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256".into(),
            dig_alg: "http://www.w3.org/2001/04/xmlenc#sha256".into(),
            digest: None,
            sig_value: None,
            key_info: None,
            cert: signer.cert_der.clone(),
        }
    }
}

fn custom_signature(t: &Token, o: &Opts) -> String {
    let digest_value = o.digest.clone().unwrap_or_else(|| b64(digest::digest(&digest::SHA256, t.assertion("").as_bytes()).as_ref()));
    let transforms: String = o.transforms.iter().map(|a| format!("<ds:Transform Algorithm=\"{a}\"></ds:Transform>")).collect();
    let si_body = format!(
        "<ds:CanonicalizationMethod Algorithm=\"{}\"></ds:CanonicalizationMethod><ds:SignatureMethod Algorithm=\"{}\"></ds:SignatureMethod><ds:Reference URI=\"{}\"><ds:Transforms>{transforms}</ds:Transforms><ds:DigestMethod Algorithm=\"{}\"></ds:DigestMethod><ds:DigestValue>{digest_value}</ds:DigestValue></ds:Reference>",
        o.c14n, o.sig_alg, o.uri, o.dig_alg
    );
    let canonical_si = format!("<ds:SignedInfo xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\">{si_body}</ds:SignedInfo>");
    let sig = o.sig_value.clone().unwrap_or_else(|| b64(&o.signer.sign(canonical_si.as_bytes())));
    let key_info = o.key_info.clone().unwrap_or_else(|| format!("<ds:KeyInfo><ds:X509Data><ds:X509Certificate>{}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>", b64(&o.cert)));
    format!("<ds:Signature xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\"><ds:SignedInfo>{si_body}</ds:SignedInfo><ds:SignatureValue>{sig}</ds:SignatureValue>{key_info}</ds:Signature>")
}

fn custom_assertion(t: &Token, o: &Opts) -> String {
    t.assertion(&custom_signature(t, o))
}

/// Everything `sign_in` does with a response, without the session: the claims, or the refusal text.
fn pipeline(xml: &str, thumbs: &[String], now: i64) -> Result<Vec<(String, String)>, String> {
    let doc = xmlsig::Doc::parse(xml.as_bytes()).map_err(|e| e.0)?;
    xmlsig::check_unique_ids(&doc).map_err(|e| e.0)?;
    let (a, id) = saml::find_assertion(&doc).map_err(|e| e.0)?;
    let v = xmlsig::verify_enveloped(&doc, a, &id, thumbs, now).map_err(|e| e.0)?;
    saml::issue_instant(&v.canonical).map_err(|e| e.0)?;
    saml::read_and_validate(&v.canonical, &[AUDIENCE.to_owned()], now).map(|t| t.claims).map_err(|e| e.0)
}

fn upn_of(claims: &[(String, String)]) -> Vec<&str> {
    claims.iter().filter(|(t, _)| t.ends_with("/upn")).map(|(_, v)| v.as_str()).collect()
}

fn refused(xml: &str, idp: &Idp, why: &str) {
    let now = session::now() as i64;
    match pipeline(xml, &[idp.thumbprint()], now) {
        Ok(c) => panic!("accepted ({why}): {c:?}"),
        Err(e) => assert!(e.contains(why), "expected '{why}', got '{e}'"),
    }
}

#[test]
fn the_reference_the_transforms_and_the_algorithms_are_pinned() {
    let idp = Idp::new();
    let t = Token::ok();
    let now = session::now() as i64;
    // Baseline.
    let good = rstr(&custom_assertion(&t, &Opts::ok(&idp)));
    assert_eq!(upn_of(&pipeline(&good, &[idp.thumbprint()], now).unwrap()), ["alice@example.test"]);
    let case = |f: &dyn Fn(&mut Opts), why: &str| {
        let mut o = Opts::ok(&idp);
        f(&mut o);
        refused(&rstr(&custom_assertion(&t, &o)), &idp, why);
    };
    // Reference URI forms: empty (whole document), another ID, no '#', xpointer, trailing blank.
    for u in ["", "#_a2", "_a1", "#_a1 ", "# _a1", "#xpointer(id('_a1'))", "#xpointer(/)", "#_A1", "http://evil.example/#_a1"] {
        case(&|o| o.uri = u.replace('\'', "&apos;"), "does not reference");
    }
    // Transforms: anything but enveloped-signature + exc-c14n, in that order.
    let xpath = "http://www.w3.org/TR/1999/REC-xpath-19991116";
    let inc = "http://www.w3.org/TR/2001/REC-xml-c14n-20010315";
    let cmts = "http://www.w3.org/2001/10/xml-exc-c14n#WithComments";
    let b64t = "http://www.w3.org/2000/09/xmldsig#base64";
    let sets: Vec<Vec<&str>> = vec![vec![], vec![ALG_ENV], vec![ALG_C14N], vec![ALG_C14N, ALG_ENV], vec![ALG_ENV, ALG_C14N, ALG_C14N], vec![ALG_ENV, xpath], vec![ALG_ENV, cmts], vec![ALG_ENV, inc], vec![ALG_ENV, b64t], vec![ALG_ENV, ALG_C14N, xpath]];
    for s in sets {
        case(&|o| o.transforms = s.iter().map(|x| x.to_string()).collect(), "transforms must be");
    }
    // Canonicalization of SignedInfo: inclusive and with-comments forms are not accepted.
    for c in [inc, cmts, "http://www.w3.org/2006/12/xml-c14n11", ""] {
        case(&|o| o.c14n = c.into(), "unsupported canonicalization");
    }
    // HMAC with the public key as the secret (the classic algorithm confusion), MD5, DSA, ECDSA, nothing.
    for a in ["http://www.w3.org/2000/09/xmldsig#hmac-sha1", "http://www.w3.org/2001/04/xmldsig-more#hmac-sha256", "http://www.w3.org/2001/04/xmldsig-more#rsa-md5", "http://www.w3.org/2000/09/xmldsig#dsa-sha1", "http://www.w3.org/2001/04/xmldsig-more#ecdsa-sha256", ""] {
        case(&|o| o.sig_alg = a.into(), "unsupported signature algorithm");
    }
    for a in ["http://www.w3.org/2001/04/xmldsig-more#md5", "http://www.w3.org/2001/04/xmlenc#sha512", ""] {
        case(&|o| o.dig_alg = a.into(), "unsupported digest algorithm");
    }
    // Digest: empty, wrong, truncated; signature value: empty, garbage, all zero, all one.
    case(&|o| o.digest = Some(String::new()), "digest");
    case(&|o| o.digest = Some(b64(&[0u8; 32])), "digest");
    let real = b64(digest::digest(&digest::SHA256, t.assertion("").as_bytes()).as_ref());
    case(&|o| o.digest = Some(real[..20].to_owned()), "digest");
    case(&|o| o.sig_value = Some(String::new()), "signature verification failed");
    case(&|o| o.sig_value = Some("AAAA".into()), "signature verification failed");
    case(&|o| o.sig_value = Some("!!!!".into()), "invalid base64");
    case(&|o| o.sig_value = Some(b64(&[0u8; 256])), "signature verification failed");
    case(&|o| o.sig_value = Some(b64(&[0xffu8; 256])), "signature verification failed");
    // KeyInfo: none, a KeyValue only, an empty X509Data.
    case(&|o| o.key_info = Some(String::new()), "no KeyInfo");
    let kv = "<ds:KeyInfo><ds:KeyValue><ds:RSAKeyValue><ds:Modulus>AQAB</ds:Modulus><ds:Exponent>AQAB</ds:Exponent></ds:RSAKeyValue></ds:KeyValue></ds:KeyInfo>";
    case(&|o| o.key_info = Some(kv.into()), "not one of the trusted");
    case(&|o| o.key_info = Some("<ds:KeyInfo><ds:X509Data></ds:X509Data></ds:KeyInfo>".into()), "not one of the trusted");
    // The signing key is not the pinned one: the attacker's certificate is in the message, alone or in front of the pinned one.
    let evil = Idp::new();
    let both = format!("<ds:KeyInfo><ds:X509Data><ds:X509Certificate>{}</ds:X509Certificate><ds:X509Certificate>{}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>", b64(&evil.cert_der), b64(&idp.cert_der));
    let mut o = Opts::ok(&evil);
    o.key_info = Some(both);
    refused(&rstr(&custom_assertion(&t, &o)), &idp, "signature verification failed");
    // The pinned certificate's bytes behind the attacker's: a different thumbprint, not a match.
    let mut o = Opts::ok(&evil);
    o.cert = [evil.cert_der.clone(), idp.cert_der.clone()].concat();
    refused(&rstr(&custom_assertion(&t, &o)), &idp, "not recognized");
    // A signature element that is not the assertion's own child.
    let sig = custom_signature(&t, &Opts::ok(&idp));
    refused(&rstr(&t.assertion(&format!("<saml:Advice>{sig}</saml:Advice>"))), &idp, "exactly one signature");
    refused(&rstr(&t.assertion(&format!("{sig}{sig}"))), &idp, "exactly one signature");
    // Extra elements around the signature's parts.
    let spiked = sig.replace("</ds:Signature>", "<ds:Object>x</ds:Object></ds:Signature>");
    refused(&rstr(&t.assertion(&spiked)), &idp, "unexpected element in the signature");
    let spiked = sig.replace("</ds:SignedInfo>", "<ds:Reference URI=\"#_a1\"></ds:Reference></ds:SignedInfo>");
    refused(&rstr(&t.assertion(&spiked)), &idp, "");
}

#[test]
fn trusted_thumbprints_are_exact() {
    let idp = Idp::new();
    let now = session::now() as i64;
    let xml = rstr(&custom_assertion(&Token::ok(), &Opts::ok(&idp)));
    let tp = idp.thumbprint();
    // Accepted in any spelling an administrator pastes ...
    for s in [tp.clone(), tp.to_lowercase(), format!(" {} ", tp.to_lowercase()), tp.as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(" ")] {
        assert!(pipeline(&xml, std::slice::from_ref(&s), now).is_ok(), "{s}");
    }
    // ... and nothing else: empty, blanks, non-hex, prefixes and extensions of the right one, no list at all.
    for s in ["", " ", "zz", ":", "\u{200e}", &tp[..2], &tp[..38], &tp[2..], &format!("{tp}00"), &format!("00{tp}")] {
        assert!(pipeline(&xml, &[s.to_owned()], now).is_err(), "'{s}' must not match");
    }
    assert!(pipeline(&xml, &[], now).is_err());
}

#[test]
fn comments_cdata_and_references_cannot_change_who_signs_in() {
    let idp = Idp::new();
    let now = session::now() as i64;
    let th = [idp.thumbprint()];
    // The classic truncation: the signer signs "alice@example.test.evil" (comments are not part of the canonical form);
    // a reader that takes the first text node would see "alice@example.test".
    let t = Token { upn: Some("alice@example.test.evil".into()), ..Token::ok() };
    let signed = rstr(&custom_assertion(&t, &Opts::ok(&idp)));
    let with_comment = signed.replace("alice@example.test.evil", "alice@example.test<!---->.evil");
    assert_ne!(signed, with_comment);
    assert_eq!(upn_of(&pipeline(&with_comment, &th, now).unwrap()), ["alice@example.test.evil"]);
    let with_comment = signed.replace("alice@example.test.evil", "alice@example.test<!--x-->.<!--y-->evil");
    assert_eq!(upn_of(&pipeline(&with_comment, &th, now).unwrap()), ["alice@example.test.evil"]);
    // CDATA and character references are the same text.
    let signed = rstr(&custom_assertion(&Token::ok(), &Opts::ok(&idp)));
    for v in ["<![CDATA[alice@example.test]]>", "&#x61;lice@example.test", "alice&#64;example.test", "ali<![CDATA[ce@exam]]>ple.test"] {
        let x = signed.replace("alice@example.test", v);
        assert_eq!(upn_of(&pipeline(&x, &th, now).unwrap()), ["alice@example.test"], "{v}");
    }
    // But changing the text is a digest failure.
    for v in ["alice@example.test<x/>@evil", "bob@example.test", "alice@example.test&amp;", "alice@example.tes&#x74;&#x30;"] {
        let x = signed.replace("alice@example.test", v);
        assert!(pipeline(&x, &th, now).is_err(), "{v}");
    }
}

#[test]
fn signature_wrapping_variants_are_refused() {
    let idp = Idp::new();
    let now = session::now() as i64;
    let th = [idp.thumbprint()];
    let good_t = Token::ok();
    let good = custom_assertion(&good_t, &Opts::ok(&idp));
    let evil_t = Token { upn: Some("bob@example.test".into()), ..Token::ok() };
    let evil = evil_t.assertion("");
    let evil_other_id = evil.replace("\"_a1\"", "\"_a2\"");
    let trust = "xmlns:t=\"http://schemas.xmlsoap.org/ws/2005/02/trust\"";
    let wrap = |inner: &str| format!("<t:RequestSecurityTokenResponse {trust}>{inner}</t:RequestSecurityTokenResponse>");
    let mut cases: Vec<(String, &str)> = Vec::new();
    // XSW: the unsigned evil assertion is where the reader looks, the signed one elsewhere.
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{evil_other_id}</t:RequestedSecurityToken><t:X>{good}</t:X>")), "more than one assertion"));
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{evil_other_id}</t:RequestedSecurityToken><Object>{good}</Object>")), "more than one assertion"));
    cases.push((wrap(&format!("<t:X>{good}</t:X><t:RequestedSecurityToken>{evil_other_id}</t:RequestedSecurityToken>")), "more than one assertion"));
    // Same ID on both: the ID check.
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{evil}</t:RequestedSecurityToken><t:X>{good}</t:X>")), "duplicate ID"));
    // The signed assertion nested inside the evil one (Advice style).
    let nested = evil_t.assertion(&format!("<saml:Advice>{good}</saml:Advice>")).replacen("\"_a1\" IssueInstant", "\"_a3\" IssueInstant", 1);
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{nested}</t:RequestedSecurityToken>")), "more than one assertion"));
    // The signature of the good assertion copied into the evil one (the digest covers the claims).
    let sig = custom_signature(&good_t, &Opts::ok(&idp));
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{}</t:RequestedSecurityToken>", evil_t.assertion(&sig))), "digest"));
    // Only the evil claims, the signature moved out of the assertion (into the response, into the token wrapper).
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{evil}</t:RequestedSecurityToken>{sig}")), "exactly one signature"));
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{sig}{evil}</t:RequestedSecurityToken>")), "ID3158"));
    // A second RequestedSecurityToken / two tokens in one.
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{good}</t:RequestedSecurityToken><t:RequestedSecurityToken>{evil_other_id}</t:RequestedSecurityToken>")), "ID4243"));
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{good}{evil_other_id}</t:RequestedSecurityToken>")), "ID3158"));
    // A collection with two responses.
    let one = format!("<t:RequestSecurityTokenResponse><t:RequestedSecurityToken>{good}</t:RequestedSecurityToken></t:RequestSecurityTokenResponse>");
    let two = format!("<t:RequestSecurityTokenResponse><t:RequestedSecurityToken>{evil_other_id}</t:RequestedSecurityToken></t:RequestSecurityTokenResponse>");
    cases.push((format!("<t:RequestSecurityTokenResponseCollection {trust}>{one}{two}</t:RequestSecurityTokenResponseCollection>"), "ID1052"));
    // The ID attribute under another name; the signature then no longer points at the assertion.
    let other_name = good.replace("AssertionID=\"_a1\"", "Id=\"_a1\"");
    cases.push((wrap(&format!("<t:RequestedSecurityToken>{other_name}</t:RequestedSecurityToken>")), "no ID"));
    for (xml, why) in &cases {
        match pipeline(xml, &th, now) {
            Ok(c) => panic!("accepted ({why}): {c:?}\n{xml}"),
            Err(e) => assert!(e.contains(why), "expected '{why}', got '{e}'"),
        }
    }
    // The honest one next to harmless noise still works (the checks above are not just refusing everything).
    let ok = wrap(&format!("<t:RequestedSecurityToken>{good}</t:RequestedSecurityToken><t:TokenType>x</t:TokenType>"));
    assert_eq!(upn_of(&pipeline(&ok, &th, now).unwrap()), ["alice@example.test"]);
}

#[test]
fn the_conditions_cannot_be_dodged() {
    let idp = Idp::new();
    let now = session::now() as i64;
    let th = [idp.thumbprint()];
    let run = |t: &Token| pipeline(&rstr(&custom_assertion(t, &Opts::ok(&idp))), &th, now);
    // Two restrictions: both must name us.
    let two = |a: &str| Token { audience: format!("{AUDIENCE}</saml:Audience></saml:AudienceRestrictionCondition><saml:AudienceRestrictionCondition><saml:Audience>{a}"), ..Token::ok() };
    assert!(run(&two(AUDIENCE)).is_ok());
    assert!(run(&two("https://other.example.test/owa/")).unwrap_err().contains("ID1038"));
    // Lookalike audiences.
    for a in ["", "https://mail.example.test/owa", "https://mail.example.test/owa/x", "https://mail.example.test.evil.example/owa/", "https://evil.example/https://mail.example.test/owa/", "https://mail.example.test:8443/owa/", "https://x@mail.example.test/owa/", "http://mail.example.test/owa/"] {
        let t = Token { audience: a.into(), ..Token::ok() };
        assert!(run(&t).is_err(), "audience '{a}'");
    }
    // Time: far past, far future, just past the skew.
    for (nb, na) in [(now - 7200, now - 3600), (now + 3600, now + 7200), (now - 7200, now - 301)] {
        assert!(run(&Token { not_before: nb, not_after: na, ..Token::ok() }).is_err(), "{nb} {na}");
    }
    // Conditions removed from the signed form: the signature no longer matches.
    let t = Token::ok();
    let signed = custom_assertion(&t, &Opts::ok(&idp));
    let no_cond = signed.replace(&format!("<saml:Conditions NotBefore=\"{}\" NotOnOrAfter=\"{}\"><saml:AudienceRestrictionCondition><saml:Audience>{AUDIENCE}</saml:Audience></saml:AudienceRestrictionCondition></saml:Conditions>", iso(t.not_before), iso(t.not_after)), "");
    assert_ne!(signed, no_cond);
    assert!(pipeline(&rstr(&no_cond), &th, now).is_err());
}

/// A deterministic mutation fuzzer: whatever happens to the signed response, the reader never panics, and when the
/// response is still accepted it says exactly what the signer said.
#[test]
fn mutated_responses_never_change_the_claims() {
    let idp = Idp::new();
    let now = session::now() as i64;
    let th = [idp.thumbprint()];
    let good = rstr(&signed_assertion(&Token::ok(), &idp));
    let expect = pipeline(&good, &th, now).unwrap();
    let mut s: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut rnd = move |n: usize| {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s % n as u64) as usize
    };
    const BITS: [&str; 16] = ["<", ">", "&", "\"", "'", "/", "!--", "-->", "<![CDATA[", "]]>", "&#x0;", "&amp;", " xmlns=\"x\"", " ID=\"_a1\"", "]", "\r"];
    let mut accepted = 0;
    for i in 0..4000 {
        let mut b = good.clone().into_bytes();
        for _ in 0..1 + rnd(3) {
            let at = rnd(b.len());
            match rnd(5) {
                0 => b[at] = b"<>&\"'/= \r\n\t!-]"[rnd(14)],
                1 => {
                    let n = (1 + rnd(40)).min(b.len() - at);
                    b.drain(at..at + n);
                }
                2 => {
                    let ins = BITS[rnd(BITS.len())].as_bytes().to_vec();
                    b.splice(at..at, ins);
                }
                3 => {
                    let n = (1 + rnd(200)).min(b.len() - at);
                    let dup = b[at..at + n].to_vec();
                    let to = rnd(b.len());
                    b.splice(to..to, dup);
                }
                _ => b[at] = rnd(256) as u8,
            }
        }
        let Ok(x) = String::from_utf8(b) else { continue };
        if let Ok(c) = pipeline(&x, &th, now) {
            accepted += 1;
            assert_eq!(c, expect, "mutation {i} changed the claims:\n{x}");
        }
    }
    // Some mutations (white space in base64, a comment) are harmless; the loop must not accept everything.
    assert!(accepted < 2000, "{accepted}");
}

#[test]
fn hostile_xml_costs_little() {
    use std::time::Instant;
    let idp = Idp::new();
    let now = session::now() as i64;
    let th = [idp.thumbprint()];
    let good = custom_assertion(&Token::ok(), &Opts::ok(&idp));
    // A huge attribute count, deep nesting, a huge number of nodes, a long text: refused or cheap.
    let big_attrs: String = (0..200).map(|i| format!(" a{i}=\"1\"")).collect();
    let deep = format!("{}{}", "<x>".repeat(200), "</x>".repeat(200));
    for (name, extra) in [("attrs", format!("<x{big_attrs}/>")), ("deep", deep), ("wide", "<x/>".repeat(50_000)), ("text", "A".repeat(400_000))] {
        let xml = rstr(&good.replacen("<saml:Conditions ", &format!("{extra}<saml:Conditions "), 1));
        let started = Instant::now();
        assert!(pipeline(&xml, &th, now).is_err(), "{name}");
        assert!(started.elapsed().as_secs() < 2, "{name} took {:?}", started.elapsed());
    }
    let laughs = "<!DOCTYPE l [<!ENTITY a \"aaaaaaaaaa\"><!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;\">]><t:RequestSecurityTokenResponse xmlns:t=\"http://schemas.xmlsoap.org/ws/2005/02/trust\">&b;</t:RequestSecurityTokenResponse>";
    assert!(pipeline(laughs, &th, now).unwrap_err().contains("DOCTYPE"));
    // Namespace declarations all the way down (the scope is copied per element): the worst case the limits allow.
    let mut doc = String::new();
    for d in 0..60 {
        doc.push_str(&format!("<x{d}"));
        for p in 0..60 {
            doc.push_str(&format!(" xmlns:p{d}_{p}=\"u\""));
        }
        doc.push('>');
    }
    doc.push_str(&"<y/>".repeat(19_000));
    for d in (0..60).rev() {
        doc.push_str(&format!("</x{d}>"));
    }
    let xml = rstr(&good.replacen("<saml:Conditions ", &format!("{doc}<saml:Conditions "), 1));
    let started = Instant::now();
    assert!(pipeline(&xml, &th, now).is_err());
    let took = started.elapsed();
    assert!(took.as_millis() < 1500, "scope copies: {took:?} for {} bytes", xml.len());
    // The same inside the limit (two levels of 60 bindings): cheap.
    let mut doc = String::new();
    for d in 0..2 {
        doc.push_str(&format!("<x{d}"));
        for p in 0..60 {
            doc.push_str(&format!(" xmlns:p{d}_{p}=\"u\" p{d}_{p}:a=\"1\""));
        }
        doc.push('>');
    }
    doc.push_str(&"<y xmlns:q=\"v\" p0_1:b=\"2\"/>".repeat(6_000));
    doc.push_str("</x1></x0>");
    let xml = rstr(&good.replacen("<saml:Conditions ", &format!("{doc}<saml:Conditions "), 1));
    let started = Instant::now();
    assert!(pipeline(&xml, &th, now).is_err());
    let took = started.elapsed();
    assert!(took.as_millis() < 1500, "scope within the limit: {took:?} for {} bytes", xml.len());
}

#[test]
fn the_reader_refuses_what_it_does_not_need() {
    for bad in [
        "<a xmlns:p=\"u\" xmlns:p=\"v\"/>",
        "<a xmlns:p=\"u\" xmlns:q=\"u\" p:x=\"1\" q:x=\"2\"/>",
        "<a x=\"&custom;\"/>",
        "<a>&#xD800;</a>",
        "<a>&#x110000;</a>",
        "<a xmlns:p=\"\"/>",
        "<a xmlns:xmlns=\"u\"/>",
        "<xmlns:a xmlns:a=\"u\"/>",
        "<a><![CDATA[x]]></b>",
        "<a/><!DOCTYPE a>",
        "<?xml version=\"1.0\"?><!DOCTYPE a [<!ENTITY % e \"x\">]><a/>",
        "<a><?php x ?></a>",
        "<a x='1' x='2'/>",
        "<a:b xmlns:a=\"u\" a:c=\"1\" a:c=\"2\"/>",
        "<a></a>trailing",
        "<a/>&amp;",
    ] {
        assert!(xmlsig::Doc::parse(bad.as_bytes()).is_err(), "{bad:?}");
    }
    // A byte order mark, comments and white space around the root are fine.
    assert!(xmlsig::Doc::parse("\u{feff}<!-- c -->\n<a/>\n<!-- d -->".as_bytes()).is_ok());
}

#[tokio::test]
async fn the_signout_reply_and_the_return_url_stay_on_their_sites() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let reply = |w: &str| format!("/owa/?wa=wsignoutcleanup1.0&wreply={}", urlenc(w));
    // Hosts that a browser reads differently from a naive splitter: backslash as slash, user information, white space.
    for w in [
        "https://evil.example\\@x.adfs.example.test/",
        "https://evil.example\\.adfs.example.test/",
        "https://evil.example/\\@x.adfs.example.test/",
        "https://evil.example\t@x.adfs.example.test/",
        "https://evil.example%2f@x.adfs.example.test/",
        "https://evil.example%5c@x.adfs.example.test/",
        "https://evil.example@evil2.example/",
        "https://adfs.example.test.evil.example/",
        "https://evil.exampleadfs.example.test/",
        "http://x.adfs.example.test/",
        "https://x.adfs.example.test:8443/",
        "//x.adfs.example.test/",
        "javascript:alert(1)//.adfs.example.test",
    ] {
        let r = send(&e, "GET", &reply(w), &[], "").await;
        assert_eq!(r.header("location"), ISSUER, "{w}");
    }
    // The issuer's own subdomain is still fine.
    let r = send(&e, "GET", &reply("https://x.adfs.example.test/p?q=1"), &[], "").await;
    assert_eq!(r.header("location"), "https://x.adfs.example.test/p?q=1");
    // The return URL of the context of a sign-in.
    let signed = rstr(&signed_assertion(&Token::ok(), &idp));
    for (ru, ok) in [
        ("/owa/?path=/mail", true),
        ("https://mail.example.test/owa/", true),
        ("//evil.example/owa/", false),
        ("/\\evil.example/owa/", false),
        ("\\\\evil.example/owa/", false),
        ("/owa@evil.example/", false),
        ("/ow", false),
        ("/other/", false),
        ("https://mail.example.test@evil.example/owa/", false),
        ("https://evil.example/owa/", false),
        ("https://mail.example.test.evil.example/owa/", false),
        ("javascript:alert(1)", false),
        ("/owa/\r\nSet-Cookie: x=1", true),
    ] {
        let body = format!("wa=wsignin1.0&wresult={}&wctx={}", urlenc(&signed), urlenc(&format!("rm=0&id=passive&ru={}", urlenc(ru))));
        let r = send(&e, "POST", "/owa/", &[("content-type", FORM), ("referer", ISSUER)], &body).await;
        if ok {
            assert_eq!(r.status, StatusCode::FOUND, "{ru:?}");
            let loc = r.header("location");
            assert!(loc.is_empty() || loc.starts_with("https://mail.example.test/owa"), "{ru:?} -> {loc}");
            assert!(r.headers.get_all("set-cookie").iter().all(|c| !c.to_str().unwrap().starts_with("x=")), "{ru:?}");
        } else {
            assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{ru:?}");
            assert!(r.cookies().iter().all(|(k, _)| k != "cadata"), "{ru:?}");
        }
    }
}

#[tokio::test]
async fn forged_and_borrowed_cookies_do_not_make_an_adfs_session() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let key = session::key(&e.state.config.data_dir);
    let tag = session::password_tag(acct.password_hash.as_deref());
    let tw = |k: &[u8], logon: i64, act: i64| {
        let v = session::seal(k, "TimeWindow", &format!("{logon}|{act}"));
        vec![("TimeWindowSig".to_owned(), session::mac(k, "TimeWindowSig", &v)), ("TimeWindow".to_owned(), v), ("TimeWindowKey".to_owned(), "AAAA".into()), ("TimeWindowIV".to_owned(), "AAAA".into())]
    };
    let now = session::now() as i64;
    let sess = |k: &[u8], flags: u32| session::issue(k, acct.id, &tag, flags, 3600).into_iter().map(|(n, v)| (n.to_owned(), v)).collect::<Vec<_>>();
    let wrong = vec![7u8; 32];
    // A session signed with another key; a time window signed with another key; a time window sealed for another cookie.
    let mut c = sess(&wrong, session::FLAG_ADFS);
    c.extend(tw(&key, now, now));
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &cookie_header(&c))], "").await.status, StatusCode::FOUND);
    let mut c = sess(&key, session::FLAG_ADFS);
    c.extend(tw(&wrong, now, now));
    let r = send(&e, "GET", "/owa/", &[("cookie", &cookie_header(&c))], "").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.header("location").starts_with(ISSUER));
    let mut c = sess(&key, session::FLAG_ADFS);
    let v = session::seal(&key, "cadata", &format!("{now}|{now}"));
    c.extend([("TimeWindowSig".into(), session::mac(&key, "TimeWindowSig", &v)), ("TimeWindow".into(), v), ("TimeWindowKey".into(), "A".into()), ("TimeWindowIV".into(), "A".into())]);
    assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &cookie_header(&c))], "").await.status, StatusCode::FOUND);
    // Garbage in the time window; negative and huge numbers.
    for (l, a) in [("x", "y"), ("-1", "-1"), ("99999999999999999999", "1"), ("", "")] {
        let v = session::seal(&key, "TimeWindow", &format!("{l}|{a}"));
        let mut c = sess(&key, session::FLAG_ADFS);
        c.extend([("TimeWindowSig".into(), session::mac(&key, "TimeWindowSig", &v)), ("TimeWindow".into(), v), ("TimeWindowKey".into(), "A".into()), ("TimeWindowIV".into(), "A".into())]);
        assert_eq!(send(&e, "GET", "/owa/", &[("cookie", &cookie_header(&c))], "").await.status, StatusCode::FOUND, "{l}|{a}");
    }
    // The forms logon takes the session flags from the client, but never the ADFS marker.
    let body = "destination=%2Fowa%2F&flags=260&username=alice%40example.test&password=secret&forcedownlevel=0";
    let r = send(&e, "POST", "/owa/auth.owa", &[("content-type", FORM)], body).await;
    let s = session::parse(&r.key_for(&e), &r.cookie_value("cadata"), &r.cookie_value("cadataTTL"), &r.cookie_value("cadataSig")).unwrap();
    assert_eq!(s.flags, session::FLAG_PRIVATE);
}

#[tokio::test]
async fn a_response_posted_twice_or_in_pieces() {
    let idp = Idp::new();
    let e = setup(&idp).await;
    let signed = rstr(&signed_assertion(&Token::ok(), &idp));
    // The first `wresult` wins: a second, unsigned one cannot replace it, and an empty first one is not a sign-in response.
    let evil = rstr(&Token { upn: Some("bob@example.test".into()), ..Token::ok() }.assertion(""));
    let body = format!("wa=wsignin1.0&wresult={}&wresult={}&wctx=&wa=wsignout1.0", urlenc(&signed), urlenc(&evil));
    let r = send(&e, "POST", "/owa/", &[("content-type", FORM), ("referer", ISSUER)], &body).await;
    let acct = e.state.store.account_by_address("alice@example.test").await.unwrap().unwrap();
    let s = session::parse(&r.key_for(&e), &r.cookie_value("cadata"), &r.cookie_value("cadataTTL"), &r.cookie_value("cadataSig")).unwrap();
    assert_eq!(s.account_id, acct.id);
    let body = format!("wa=wsignin1.0&wresult=&wresult={}", urlenc(&signed));
    let r = send(&e, "POST", "/owa/", &[("content-type", FORM), ("referer", ISSUER)], &body).await;
    assert_eq!(r.status.as_u16(), 440);
    // A response too large to read.
    let big = format!("wa=wsignin1.0&wresult={}", "A".repeat(600 * 1024));
    let r = send(&e, "POST", "/owa/", &[("content-type", FORM), ("referer", ISSUER)], &big).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    // Invalid UTF-8 in the form arrives as replacement characters: the XML is then wrong, not the server.
    let r = send(&e, "POST", "/owa/", &[("content-type", FORM), ("referer", ISSUER)], "wa=wsignin1.0&wresult=%ff%fe%3Ca%2F%3E").await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert!(r.cookies().iter().all(|(k, _)| k != "cadata"));
}
