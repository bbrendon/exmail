//! AD FS claims sign-in for Outlook on the web: the WS-Federation passive profile.
//!
//!
//! The flow, with the vdir flag `AdfsAuthentication` on and the organization's issuer, audience and signing certificate set:
//!
//! 1. an unauthenticated GET under `/owa/` is redirected to the issuer with `wa=wsignin1.0&wtrealm=https://<host>/owa/&wctx=...&wct=...`;
//!    anything that is not a plain GET (AJAX, POST, `oeh=1`) gets `440 Login Timeout`;
//! 2. the identity provider posts the response (`wa=wsignin1.0`, `wresult` = WS-Trust response with a SAML assertion, `wctx`) to
//!    `/owa/`; the assertion is checked ([`crate::xmlsig`], [`crate::saml`]), the user is found by the `upn` claim, and the session is
//!    issued: the cookies `FedAuth` (WIF session), `TimeWindow`, `TimeWindowKey`, `TimeWindowIV`, `TimeWindowSig` (Exchange's time
//!    window) plus the server's own session cookies ([`crate::session`], flag [`session::FLAG_ADFS`]);
//! 3. every request of such a session is checked against the time window (23 hours since sign-in, and the organization's activity
//!    timeout since the last user action, which renews it);
//! 4. logoff sends the browser to the issuer with `wa=wsignout1.0`.

use crate::{Req, logon, redirect, saml, session, xmlsig};
use axum::{
    body::Body,
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_store::AdfsState;

/// `AdfsFederationAuthModule.timeBasedAuthenticationTimeoutIntervalDefault`.
const TIME_BASED_SECS: i64 = 23 * 3600;
/// `SessionSecurityTokenHandler.DefaultLifetime` (WIF): the session token lives 10 hours, or until the assertion ends.
const SESSION_SECS: i64 = 10 * 3600;
/// Most `wresult` bytes read: a response with a certificate chain is a few tens of kilobytes.
const MAX_FORM: usize = 512 * 1024;
const ERROR_PAGE: &str = "/owa/auth/errorfe.aspx";

/// The ADFS configuration in force for this request.
pub(crate) struct Active {
    pub issuer: String,
    audiences: Vec<String>,
    thumbprints: Vec<String>,
    /// `HasOtherAuthenticationMethod`: forms or Windows authentication is on besides ADFS.
    other_auth: bool,
    /// The activity timeout in seconds; `None` when `ActivityBasedAuthenticationTimeoutDisabled`.
    activity: Option<i64>,
}

/// Reads the settings; `None` when ADFS is off or incomplete (`InitStaticVariables` leaves it off then).
pub(crate) async fn active(r: &Req) -> Option<Active> {
    let st = match r.state.store.adfs_state().await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(error = %e, "cannot read the ADFS settings");
            return None;
        }
    };
    from_state(r, st)
}

fn from_state(r: &Req, st: AdfsState) -> Option<Active> {
    if st.vdir.adfs != Some(true) || !st.config.usable() {
        return None;
    }
    // Windows authentication counts as on unless the administrator turned it off (the server accepts NTLM and Negotiate).
    let other_auth = st.vdir.forms.unwrap_or(r.state.config.owa.forms) || st.vdir.windows.unwrap_or(true);
    Some(Active {
        issuer: st.config.issuer.clone().unwrap_or_default(),
        audiences: st.config.audience_uris,
        thumbprints: st.config.sign_thumbprints,
        other_auth,
        activity: (!st.activity_disabled).then_some(st.activity_secs as i64),
    })
}

/// `Utility.PreferAdfsAuthentication` / `ExplicitPreferAdfsAuthentication`.
fn prefer_adfs(r: &Req, a: &Active) -> bool {
    let cross = r.query("cross");
    let explicit = cross.as_deref().is_some_and(|c| c != "0");
    if a.other_auth && !explicit {
        if cross.is_none() {
            return match r.query("rfr") {
                Some(v) => v.eq_ignore_ascii_case("admin"),
                None => true,
            };
        }
        return false;
    }
    true
}

fn ajax(r: &Req) -> bool {
    r.header("x-requested-with") == Some("XMLHttpRequest")
}

/// `Utility.IsNotOwaGetOrOehRequest`: anything but a GET without `oeh=1&`.
fn not_get_or_oeh(r: &Req) -> bool {
    r.method != Method::GET || r.query.contains("oeh=1&")
}

fn now() -> i64 {
    session::now() as i64
}

/// The URL the client asked for as ASP.NET's `Request.RawUrl` (path and query, the path percent-encoded).
fn raw_url(r: &Req) -> String {
    use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
    const SET: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'#').add(b'%').add(b'<').add(b'>').add(b'?').add(b'`').add(b'{').add(b'}');
    let p = utf8_percent_encode(&r.path, SET).to_string();
    if r.query.is_empty() { p } else { format!("{p}?{}", r.query) }
}

/// `WSFederationAuthenticationModule.RedirectToIdentityProvider` as `AdfsFederationAuthModule` configures it: the realm is
/// `https://<host>/owa/`, `wfresh=0` when the user must sign in again. Parameter order and encoding are WIF's
/// (`CreateSignInRequest`, `WSFederationMessage.WriteQueryString`).
pub(crate) fn sign_in_url(r: &Req, a: &Active, return_url: &str, fresh: bool) -> String {
    let realm = format!("{}://{}/owa/", r.scheme, r.host);
    let wctx = format!("rm=0&id=passive&ru={}", logon::enc(return_url));
    let wct = chrono::DateTime::from_timestamp(now(), 0).map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default();
    let mut q = format!("wa=wsignin1.0&wtrealm={}", logon::enc(&realm));
    if fresh {
        q.push_str("&wfresh=0");
    }
    q.push_str(&format!("&wctx={}&wct={}", logon::enc(&wctx), logon::enc(&wct)));
    format!("{}{}{q}", a.issuer, if a.issuer.contains('?') { '&' } else { '?' })
}

/// `AdfsFederationAuthModule.GetSignOutUri`.
fn sign_out_url(a: &Active, reply: Option<&str>) -> String {
    let base = format!("{}{}wa=wsignout1.0", a.issuer, if a.issuer.contains('?') { '&' } else { '?' });
    match reply {
        Some(u) => format!("{base}&wreply={}", logon::enc(u)),
        None => base,
    }
}

fn set_cookie(resp: &mut Response, name: &str, value: &str) {
    logon::add_cookie(resp, &format!("{name}={value}; path=/; secure; HttpOnly"));
}

fn expire_cookie(resp: &mut Response, name: &str) {
    logon::add_cookie(resp, &format!("{name}=; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT; secure; HttpOnly"));
}

/// `AdfsTimeBasedLogonCookie.DeleteAdfsAuthCookies`, `SessionAuthenticationModule.DeleteSessionTokenCookie`, `Utility.DeleteFbaAuthCookies`.
fn delete_cookies(resp: &mut Response) {
    logon::delete_cookies(resp);
    for n in ["FedAuth", "TimeWindow", "TimeWindowKey", "TimeWindowIV", "TimeWindowSig"] {
        expire_cookie(resp, n);
    }
}

/// `AdfsTimeBasedLogonCookie.AddToResponse`. Exchange encrypts the two times with a fresh AES key and sends the key and IV
/// RSA-encrypted to the server certificate (`TimeWindowKey`, `TimeWindowIV`) with a signature cookie (`TimeWindowSig`) that is the
/// RSA encryption of a constant. Only this server reads them, so `TimeWindow` is a signed token and `TimeWindowSig` its MAC;
/// `TimeWindowKey` and `TimeWindowIV` are sent with the same names and size (RSA-2048 ciphertexts) but carry random bytes.
fn time_window_cookies(resp: &mut Response, key: &[u8], logon_time: i64, last_activity: i64) {
    let tw = session::seal(key, "TimeWindow", &format!("{logon_time}|{last_activity}"));
    let sig = session::mac(key, "TimeWindowSig", &tw);
    let junk = || {
        use base64::Engine as _;
        let mut b = [0u8; 256];
        let _ = getrandom::fill(&mut b);
        base64::engine::general_purpose::STANDARD.encode(b)
    };
    set_cookie(resp, "TimeWindow", &tw);
    set_cookie(resp, "TimeWindowKey", &junk());
    set_cookie(resp, "TimeWindowIV", &junk());
    set_cookie(resp, "TimeWindowSig", &sig);
}

/// The logon and last-activity time of the `TimeWindow` cookies.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TimeWindow {
    pub logon: i64,
    pub activity: i64,
}

fn read_time_window(r: &Req, key: &[u8]) -> Option<TimeWindow> {
    let tw = r.cookie("TimeWindow")?;
    let sig = r.cookie("TimeWindowSig")?;
    r.cookie("TimeWindowKey")?;
    r.cookie("TimeWindowIV")?;
    if session::mac(key, "TimeWindowSig", &tw) != sig {
        return None;
    }
    let p = session::open(key, "TimeWindow", &tw)?;
    let (l, a) = p.split_once('|')?;
    Some(TimeWindow { logon: l.parse().ok()?, activity: a.parse().ok()? })
}

/// `AdfsFederationAuthModule.Relogon` / `LogoutAndRedirectToLogonPage`: the cookies are deleted; an AJAX or non-GET request gets
/// 440, a page request goes to the identity provider again, asking for a fresh sign-in (`wfresh=0`). (Exchange sends the browser
/// through the ECP page `TimeoutLogout.aspx`, which this server does not have.)
fn relogon(r: &Req, a: &Active) -> Response {
    let mut resp = if ajax(r) || not_get_or_oeh(r) { login_timeout() } else { redirect(StatusCode::FOUND, &sign_in_url(r, a, &raw_url(r), true)) };
    delete_cookies(&mut resp);
    resp
}

/// `response.StatusCode = 440; StatusDescription = "Login Timeout"` (no body).
fn login_timeout() -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::from_u16(440).expect("440 is a valid status code");
    resp
}

/// What `AdfsFederationAuthModule` does with a request that has no valid session.
pub(crate) fn unauthenticated(r: &Req, a: &Active) -> Response {
    // `request.FilePath.StartsWith("/owa/")`: only below the application path; `/owa` itself is sent to `/owa/`.
    if !r.path.to_ascii_lowercase().starts_with("/owa/") {
        let raw = raw_url(r);
        let at = raw.find(['?']).unwrap_or(raw.len());
        let mut to = raw;
        to.insert(at, '/');
        return redirect(StatusCode::FOUND, &format!("{}://{}{}", r.scheme, r.host, to));
    }
    if ajax(r) || not_get_or_oeh(r) {
        return login_timeout();
    }
    redirect(StatusCode::FOUND, &sign_in_url(r, a, &raw_url(r), false))
}

/// The `msg` redirect of the error handlers: `X-AdfsError` carries the exception text.
fn error_redirect(r: &Req, msg: &str, detail: &str) -> Response {
    let mut resp = redirect(StatusCode::FOUND, &format!("{}://{}{ERROR_PAGE}?msg={msg}", r.scheme, r.host));
    let clean: String = detail.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if let Ok(v) = HeaderValue::from_str(&clean) {
        resp.headers_mut().insert("X-AdfsError", v);
    }
    for n in ["TimeWindow", "TimeWindowKey", "TimeWindowIV", "TimeWindowSig"] {
        expire_cookie(&mut resp, n);
    }
    resp
}

/// `/owa/auth/errorfe.aspx`: the front end's error page. A plain page; the `msg` is not shown.
pub(crate) fn error_page() -> Response {
    let mut resp = Response::new(Body::from(
        "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.0 Transitional//EN\">\n<html>\n<head>\n<meta http-equiv=\"Content-Type\" content=\"text/html; CHARSET=utf-8\">\n<title>Outlook</title>\n</head>\n<body>\n<div>Something went wrong.</div>\n</body>\n</html>\n",
    ));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    resp
}

// ------------------------------------------------------------------------------------------------------------------
// Routing hooks (called from `lib.rs`).

/// Requests handled before the anonymous routes: the ADFS logoff, the sign-in response and the sign-out cleanup.
/// The cheap checks come first so that requests of other kinds cost nothing.
pub(crate) async fn pre_route(r: &Req, body: &mut Body) -> Option<Response> {
    let logoff = r.cookie("TimeWindow").is_some() && (r.lpath.ends_with("/logoff.owa") || r.lpath.ends_with("/logoff.aspx"));
    let cleanup = r.method == Method::GET && r.query("wa").as_deref() == Some("wsignoutcleanup1.0");
    let signin = r.method == Method::POST
        && matches!(r.lpath.as_str(), "/owa" | "/owa/default.aspx")
        && r.header("content-type").is_some_and(|c| c.to_ascii_lowercase().starts_with("application/x-www-form-urlencoded"))
        && r.headers.contains_key(header::REFERER);
    if !(logoff || cleanup || signin) {
        return None;
    }
    let a = active(r).await?;
    if logoff {
        // `IsAdfsLogoffRequest`: the cookies go and the browser signs out of the identity provider.
        let mut resp = redirect(StatusCode::FOUND, &sign_out_url(&a, None));
        delete_cookies(&mut resp);
        return Some(resp);
    }
    if cleanup {
        return Some(sign_out_cleanup(r, &a));
    }
    // `AdfsFederationAuthModule.IsSignInResponse`: the referrer is the issuer, or an origin without a path.
    let referrer = r.header("referer").unwrap_or_default();
    let origin_only = match referrer.split_once("://") {
        Some((_, rest)) => matches!(rest.find('/').map(|i| &rest[i..]), None | Some("/")),
        None => false,
    };
    let from_issuer = referrer.len() >= a.issuer.len() && referrer.is_char_boundary(a.issuer.len()) && referrer[..a.issuer.len()].eq_ignore_ascii_case(&a.issuer);
    if !(from_issuer || origin_only) {
        return None;
    }
    let bytes = match axum::body::to_bytes(std::mem::take(body), MAX_FORM).await {
        Ok(b) => b,
        Err(_) => return Some(StatusCode::PAYLOAD_TOO_LARGE.into_response()),
    };
    let mut wa = None;
    let mut wresult = None;
    let mut wctx = None;
    for (k, v) in form_urlencoded::parse(&bytes) {
        match &*k {
            "wa" if wa.is_none() => wa = Some(v.into_owned()),
            "wresult" if wresult.is_none() => wresult = Some(v.into_owned()),
            "wctx" if wctx.is_none() => wctx = Some(v.into_owned()),
            _ => {}
        }
    }
    // `IsSignInResponse`: `wa=wsignin1.0` and a `wresult`.
    let (Some("wsignin1.0"), Some(wresult)) = (wa.as_deref(), wresult.filter(|w| !w.is_empty())) else { return None };
    Some(sign_in(r, &a, &wresult, wctx.as_deref().unwrap_or_default()).await)
}

/// `WSFederationAuthenticationModule` on `wa=wsignoutcleanup1.0`: the session is deleted; with a `wreply` on the issuer's site
/// the browser goes there, else the sign-out image is the answer.
fn sign_out_cleanup(r: &Req, a: &Active) -> Response {
    let mut resp = match r.query("wreply") {
        Some(reply) => {
            // `GetSignOutRedirectUrl`: same scheme and port as the issuer and the issuer's host or a subdomain of it.
            let host_port = |u: &str| -> Option<(String, String, String)> {
                // A browser reads a backslash as a slash and ignores tabs and line breaks (WHATWG URL): `https://evil\@a.issuer/`
                // is the host `evil`. .NET's `Uri` reads it the same way, so the original refuses it as well.
                if u.chars().any(|c| c == '\\' || c == '%' || c.is_control() || c.is_whitespace() || !c.is_ascii()) {
                    return None;
                }
                let (scheme, rest) = u.split_once("://")?;
                let auth = rest.split(['/', '?', '#']).next()?;
                // User information ends at the last '@'.
                let auth = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
                let (h, p) = match auth.rsplit_once(':') {
                    Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p.to_owned()),
                    _ => (auth, if scheme.eq_ignore_ascii_case("https") { "443".into() } else { "80".into() }),
                };
                if h.is_empty() || !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') {
                    return None;
                }
                Some((scheme.to_ascii_lowercase(), h.to_ascii_lowercase(), p))
            };
            let ok = match (host_port(&reply), host_port(&a.issuer)) {
                (Some((s1, h1, p1)), Some((s2, h2, p2))) => s1 == s2 && p1 == p2 && (h1 == h2 || h1.ends_with(&format!(".{h2}"))),
                _ => false,
            };
            redirect(StatusCode::FOUND, if ok { &reply } else { &a.issuer })
        }
        None => {
            let mut resp = Response::new(Body::from(SIGN_OUT_GIF.to_vec()));
            resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("image/gif"));
            resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }
    };
    let _ = r;
    delete_cookies(&mut resp);
    resp
}

/// WIF's `_signOutImage`: a 17x13 GIF with a green tick.
const SIGN_OUT_GIF: [u8; 143] = [
    71, 73, 70, 56, 57, 97, 17, 0, 13, 0, 162, 0, 0, 255, 255, 255, 169, 240, 169, 125, 232, 125, 82, 224, 82, 38, 216, 38, 0, 0, 0, 0, 0, 0, 0, 0, 0, 33, 249, 4, 5, 0, 0, 5, 0, 44, 0, 0, 0, 0, 17, 0, 13, 0, 0, 8, 84, 0, 11, 8, 28, 72, 112, 32,
    128, 131, 5, 19, 22, 56, 24, 128, 64, 0, 0, 10, 13, 54, 116, 8, 49, 226, 193, 1, 4, 6, 32, 36, 88, 113, 97, 0, 140, 26, 11, 30, 68, 8, 64, 0, 129, 140, 29, 5, 2, 56, 73, 209, 36, 202, 132, 37, 79, 14, 112, 73, 81, 97, 76, 150, 53, 109, 210, 36,
    32, 32, 37, 76, 151, 33, 35, 26, 20, 16, 84, 168, 65, 159, 9, 3, 2, 0, 59,
];

/// `AdfsSessionAuthModule.GetClaimsFromSecurityToken` and the lookup of the user.
///
/// Exchange finds the user by the `primarysid` claim in Active Directory (`FindBySid`) and falls back to the UPN when the claim is
/// absent. This server has no security identifiers: the `primarysid` claim is checked for duplicates and otherwise ignored, and the
/// user is the mailbox whose SMTP address (primary or alias) is the `upn` claim.
async fn user_of(r: &Req, claims: &[(String, String)]) -> Result<ex_store::Account, (&'static str, String)> {
    const SID: &str = "http://schemas.microsoft.com/ws/2008/06/identity/claims/primarysid";
    const UPN: &str = "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/upn";
    let (mut sid, mut upn): (Option<&str>, Option<&str>) = (None, None);
    for (t, v) in claims {
        if t == SID {
            if sid.replace(v).is_some() {
                return Err(("DuplicateClaims", "Primary SID claim sent multiple times.".into()));
            }
        } else if t == UPN && upn.replace(v).is_some() {
            return Err(("DuplicateClaims", "UPN claim sent multiple times.".into()));
        }
    }
    let Some(upn) = upn.filter(|u| !u.trim().is_empty()) else { return Err(("UpnClaimMissing", "No UPN claim was found.".into())) };
    // `SmtpAddress.Parse(upn)`.
    let valid = matches!(upn.split_once('@'), Some((l, d)) if !l.is_empty() && !d.is_empty() && !d.contains('@') && !upn.chars().any(|c| c.is_whitespace() || c.is_control()));
    if !valid {
        return Err(("InvalidUpn", format!("'{upn}' is not a valid SMTP address.")));
    }
    let store = &r.state.store;
    let denied = || ("AccessDenied", format!("The user '{upn}' is not a mailbox of this organization."));
    let acct = match store.account_by_address(upn).await {
        Ok(Some(a)) => a,
        Ok(None) => return Err(denied()),
        Err(e) => {
            tracing::error!(error = %e, "store error in the ADFS sign-in");
            return Err(("AccessDenied", "internal error".into()));
        }
    };
    match store.account_profile(acct.id).await {
        Ok(p) if p.kind.may_login() => Ok(acct),
        _ => Err(denied()),
    }
}

/// Exchange's reaction to a bad token: `SecurityTokenException` -> `msg=WrongAudienceUriOrBadSigningCert`.
fn bad_token(r: &Req, detail: &str) -> Response {
    tracing::info!(detail, "ADFS sign-in refused");
    error_redirect(r, "WrongAudienceUriOrBadSigningCert", detail)
}

/// The assertion of a sign-in response, signed by one of the trusted certificates.
fn read_token(wresult: &str, thumbprints: &[String], now: i64) -> Result<xmlsig::Verified, String> {
    let doc = xmlsig::Doc::parse(wresult.as_bytes()).map_err(|e| format!("ID3000: The wresult is not valid: {}", e.0))?;
    xmlsig::check_unique_ids(&doc).map_err(|e| e.0)?;
    let (assertion, id) = saml::find_assertion(&doc).map_err(|e| e.0)?;
    xmlsig::verify_enveloped(&doc, assertion, &id, thumbprints, now).map_err(|e| e.0)
}

/// `WSFederationAuthenticationModule.SignInWithResponseMessage` with Exchange's handlers.
async fn sign_in(r: &Req, a: &Active, wresult: &str, wctx: &str) -> Response {
    let t = now();
    // 1. Read the response: the assertion, signed by a trusted certificate (WIF reads and verifies the signature in ReadToken).
    // On a thread for such work: anyone can send one, and the threads that serve the connections must not wait for it.
    let (text, thumbprints) = (wresult.to_owned(), a.thumbprints.clone());
    let verified = match tokio::task::spawn_blocking(move || read_token(&text, &thumbprints, t)).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return bad_token(r, &e),
        Err(e) => return bad_token(r, &format!("reading the token failed: {e}")),
    };
    // 2. `AdfsFederationAuthModule_SecurityTokenReceived`: the assertion must not be older than the time windows (IssueInstant).
    let issued = match saml::issue_instant(&verified.canonical) {
        Ok(i) => i,
        Err(e) => return bad_token(r, &e.0),
    };
    let age = t - issued;
    if age >= TIME_BASED_SECS || a.activity.is_some_and(|w| age >= w) {
        // `Relogon` of a sign-in response: sign out at the issuer and come back to this URL.
        let mut resp = redirect(StatusCode::FOUND, &sign_out_url(a, Some(&format!("{}://{}{}", r.scheme, r.host, raw_url(r)))));
        delete_cookies(&mut resp);
        return resp;
    }
    // 3. Conditions (time, audience) and claims.
    let token = match saml::read_and_validate(&verified.canonical, &a.audiences, t) {
        Ok(x) => x,
        Err(e) => return bad_token(r, &e.0),
    };
    let acct = match user_of(r, &token.claims).await {
        Ok(a) => a,
        Err((reason, detail)) => return error_redirect(r, reason, &detail),
    };
    // 4. The return URL of the context (`GetReturnUrlFromResponse`): inside the application.
    let ru = form_urlencoded::parse(wctx.as_bytes()).find(|(k, _)| k == "ru").map(|(_, v)| v.into_owned()).unwrap_or_default();
    let target = if ru.is_empty() {
        format!("{}://{}/owa/", r.scheme, r.host)
    } else {
        match app_relative(r, &ru) {
            Some(u) => u,
            // `FederationException` ID3206: not handled by Exchange, an error page of the server.
            None => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    };
    tracing::info!(user = %acct.primary_address, signer = %verified.thumbprint, "OWA sign-in through AD FS");
    // 5. The session: it ends with the assertion, at the latest after the WIF session lifetime (10 hours).
    let mut life = SESSION_SECS;
    if let Some(na) = token.not_on_or_after {
        life = life.min(na - t);
    }
    if life <= 0 {
        return bad_token(r, "ID4223: The assertion has already ended.");
    }
    let key = r.key();
    let pwtag = match session::current_tag(&r.state.store, &acct).await {
        Ok(t) => t,
        Err(e) => {
            tracing::error!(error = %e, "store error in the AD FS sign-in");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    let mut resp = redirect(StatusCode::FOUND, &target.replace('\n', "%0A"));
    for (n, v) in session::issue(&key, acct.id, &pwtag, session::FLAG_ADFS, life as u64) {
        set_cookie(&mut resp, n, &v);
    }
    // WIF's session cookie `FedAuth` (the claims principal; here the user, signed). One cookie: it is far below the chunk size.
    set_cookie(&mut resp, "FedAuth", &session::seal(&key, "FedAuth", &format!("{}|{t}|{}", acct.id, t + life)));
    time_window_cookies(&mut resp, &key, t, t);
    resp
}

/// `ControlUtil.IsAppRelative`: the return URL must lie inside the application (`/owa/...` on this host).
fn app_relative(r: &Req, ru: &str) -> Option<String> {
    let path_ok = |p: &str| {
        let l = p.to_ascii_lowercase();
        l == "/owa" || l.starts_with("/owa/") || l.starts_with("/owa?")
    };
    if ru.starts_with('/') && !ru.starts_with("//") {
        return path_ok(ru).then(|| format!("{}://{}{ru}", r.scheme, r.host));
    }
    let (scheme, rest) = ru.split_once("://")?;
    let i = rest.find('/').unwrap_or(rest.len());
    let (auth, path) = rest.split_at(i);
    (scheme.eq_ignore_ascii_case(r.scheme) && auth.eq_ignore_ascii_case(&r.host) && path_ok(path)).then(|| ru.to_owned())
}

// ------------------------------------------------------------------------------------------------------------------
// Authentication of requests.

/// The checks of a request that carries a session of the ADFS sign-in: the `TimeWindow` cookies must be intact, the logon at most
/// 23 hours ago and the last user action within the activity timeout. Returns the (possibly renewed) window.
pub(crate) async fn check_session(r: &Req) -> Result<TimeWindow, Response> {
    let Some(a) = active(r).await else {
        // ADFS was switched off: its sessions end.
        let mut resp = logon::redirect_to_logon(r, &r.full_url(), logon::Reason::None);
        delete_cookies(&mut resp);
        return Err(resp);
    };
    if r.cookie("TimeWindow").is_none() {
        return Err(unauthenticated(r, &a));
    }
    let key = r.key();
    let Some(tw) = read_time_window(r, &key) else { return Err(relogon(r, &a)) };
    let t = now();
    if t - tw.logon >= TIME_BASED_SECS || a.activity.is_some_and(|w| t - tw.activity >= w) {
        return Err(relogon(r, &a));
    }
    Ok(tw)
}

/// `Utility.IsOwaUserActivityRequest`: not a background request (`X-UserActivity: 0`, `UA=0`, `ping.owa`) and not a resource.
pub(crate) fn is_user_activity(r: &Req) -> bool {
    const RESOURCES: [&str; 23] = [
        ".gif", ".jpg", ".css", ".xap", ".js", ".wav", ".htm", ".html", ".png", ".msi", ".appxbundle", ".crx", ".ico", ".json", ".mp3", ".axd", ".eot", ".ttf", ".svg", ".woff", ".docx", ".xlsx", ".pptx",
    ];
    r.header("x-useractivity") != Some("0") && r.query("UA").as_deref() != Some("0") && !r.lpath.ends_with("ping.owa") && !RESOURCES.iter().any(|e| r.lpath.ends_with(e))
}

/// Renews the `TimeWindow` cookies after a user action (`cookie.Renew(); cookie.AddToResponse`).
pub(crate) fn renew(resp: &mut Response, key: &[u8], tw: TimeWindow) {
    time_window_cookies(resp, key, tw.logon, now());
}

/// What `authenticate` answers when nothing authenticated the request and ADFS is the way in; `None`: use forms or Basic.
pub(crate) async fn challenge(r: &Req) -> Option<Response> {
    let a = active(r).await?;
    prefer_adfs(r, &a).then(|| unauthenticated(r, &a))
}

/// Authentication schemes the administrator turned off on the virtual directory (`Set-OwaVirtualDirectory -BasicAuthentication
/// $false` ...) and the forms logon. Only an explicit `$false` closes a way in; unset keeps the server's behaviour.
pub(crate) struct Closed {
    pub forms: bool,
    pub basic: bool,
    pub windows: bool,
}

pub(crate) async fn closed(r: &Req) -> Closed {
    match r.state.store.adfs_state().await {
        Ok(s) => Closed { forms: s.vdir.forms == Some(false), basic: s.vdir.basic == Some(false), windows: s.vdir.windows == Some(false) },
        Err(_) => Closed { forms: false, basic: false, windows: false },
    }
}
