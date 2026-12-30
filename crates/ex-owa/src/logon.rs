//! The forms logon: `/owa/auth/logon.aspx` and `POST /owa/auth.owa`.
//!
//! The page itself is the ASPX template of the
//! Exchange install in the client directory ([`crate::logonpage`]); without it exmail serves a plain form with the same
//! fields, texts and form action.

use crate::{Req, html_escape, redirect, session};
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_auth::Credentials;

/// `Logon.LogonReason` (query parameter `reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    None = 0,
    Logoff = 1,
    InvalidCredentials = 2,
    Timeout = 3,
    ChangePasswordLogoff = 4,
}

impl Reason {
    fn parse(s: Option<&str>) -> Reason {
        match s {
            Some("1") => Reason::Logoff,
            Some("2") => Reason::InvalidCredentials,
            Some("3") => Reason::Timeout,
            Some("4") => Reason::ChangePasswordLogoff,
            _ => Reason::None,
        }
    }
    /// Strings `InvalidCredentialsMessage`, `LogoffMessage`, `TimeoutMessage`, `LogoffChangePasswordMessage`.
    fn text(self) -> Option<&'static str> {
        match self {
            Reason::None => None,
            Reason::Logoff => Some("You've successfully signed out of Outlook. Please close all browser windows."),
            Reason::InvalidCredentials => Some("The user name or password you entered isn't correct. Try entering it again."),
            Reason::Timeout => Some("Your session has timed out. To protect your account from unauthorized access, the connection to your mailbox is closed after a period of inactivity. Please re-enter your user name and password."),
            Reason::ChangePasswordLogoff => Some("Your password has been changed. You can now sign in with your new password."),
        }
    }
}

/// `HttpUtility.UrlEncode`: letters, digits and `-_.!*()` stay, a space is `+`, everything else is `%xx` (lower case).
pub(crate) fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'*' | b'(' | b')' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{b:02x}")),
        }
    }
    o
}

/// `https://<host>/owa/auth/logon.aspx?url=<url>&reason=<n>` (`FbaModule.RedirectToFbaLogon`).
pub fn logon_url(r: &Req, url: &str, reason: Reason) -> String {
    format!("{}://{}/owa/auth/logon.aspx?url={}&reason={}", r.scheme, r.host, enc(url), reason as i32)
}

/// The 302 to the logon page. Also deletes the FBA cookies, as `Utility.DeleteFbaAuthCookies` does.
pub fn redirect_to_logon(r: &Req, url: &str, reason: Reason) -> Response {
    let mut resp = redirect(StatusCode::FOUND, &logon_url(r, url, reason));
    delete_cookies(&mut resp);
    resp
}

/// `FbaModule.Send440Response`: status 440 "Login Timeout", cookies deleted, `Connection: close`.
pub fn login_timeout(is_post: bool) -> Response {
    let body = if is_post {
        "<HTML><SCRIPT>if (parent.navbar != null) parent.location = self.location;else self.location = self.location;</SCRIPT><BODY>440 Login Timeout</BODY></HTML>"
    } else {
        "<HTML><BODY>440 Login Timeout</BODY></HTML>"
    };
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::from_u16(440).expect("440 is a valid status code");
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html"));
    resp.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
    delete_cookies(&mut resp);
    resp
}

pub fn delete_cookies(resp: &mut Response) {
    for n in ["cadata", "cadataTTL", "cadataSig", "cadataKey", "cadataIV"] {
        add_cookie(resp, &format!("{n}=; path=/; expires=Thu, 01 Jan 1970 00:00:00 GMT; secure; HttpOnly"));
    }
}

pub fn add_cookie(resp: &mut Response, cookie: &str) {
    if let Ok(v) = HeaderValue::from_str(cookie) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
}

fn page_context(r: &Req, dir: std::path::PathBuf, kind: crate::logonpage::Kind) -> crate::logonpage::Context {
    crate::logonpage::Context {
        kind,
        client_dir: dir,
        scheme: r.scheme.to_owned(),
        host: r.host.clone(),
        query: form_urlencoded::parse(r.query.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect(),
        user_agent: r.header("user-agent").unwrap_or("").to_owned(),
        cookie_pal: r.cookie("PALEnabled"),
        cookie_layout: r.cookie("Layout"),
    }
}

/// Whether the client directory has Exchange's own page for `kind`.
pub(crate) fn has_template(r: &Req, kind: crate::logonpage::Kind) -> bool {
    r.state.config.owa.client_dir.as_deref().is_some_and(|d| crate::logonpage::available(d, kind))
}

/// An ASPX page of `OwaPage`: no caching, and the logon page also `X-Frame-Options` (`Logon.OnPreRender`).
fn aspx_response(html: String, frame_options: bool) -> Response {
    let mut resp = Response::new(Body::from(html));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(header::EXPIRES, HeaderValue::from_static("-1"));
    if frame_options {
        h.insert("X-Frame-Options", HeaderValue::from_static("SAMEORIGIN"));
    }
    resp
}

async fn render_aspx(r: &Req, kind: crate::logonpage::Kind) -> Option<Response> {
    if !has_template(r, kind) {
        return None;
    }
    let dir = r.state.config.owa.client_dir.clone()?;
    let ctx = page_context(r, dir, kind);
    match tokio::task::spawn_blocking(move || crate::logonpage::render(ctx)).await {
        Ok(Ok(html)) => Some(aspx_response(html, kind == crate::logonpage::Kind::Logon)),
        Ok(Err(e)) => {
            tracing::error!(error = %e, "rendering the OWA logon page from the client directory failed");
            Some(StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        Err(_) => Some(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    }
}

/// `GET /owa/auth/logoff.aspx` (only when the client directory has Exchange's page).
pub async fn logoff_page(r: &Req) -> Response {
    render_aspx(r, crate::logonpage::Kind::Logoff).await.unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
}

/// `GET /owa/auth/logon.aspx`: Exchange's page from the client directory, else a plain form with the same fields.
pub async fn page(r: &Req) -> Response {
    if let Some(resp) = render_aspx(r, crate::logonpage::Kind::Logon).await {
        return resp;
    }
    plain_page(r)
}

/// The fallback of a server without client files: the same form fields and texts, unstyled.
fn plain_page(r: &Req) -> Response {
    let reason = Reason::parse(r.query("reason").as_deref());
    // `Logon.Destination`: the `url` parameter, or the OWA root.
    let dest = r.query("url").unwrap_or_else(|| format!("{}://{}/owa", r.scheme, r.host));
    let msg = reason.text().map(|t| format!("<div id=\"signInErrorDiv\" class=\"signInError\" role=\"alert\" tabIndex=\"0\">{}</div>", html_escape(t))).unwrap_or_default();
    let html = format!(
        "<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.0 Transitional//EN\">\n<html>\n<head>\n<meta http-equiv=\"Content-Type\" content=\"text/html; CHARSET=utf-8\">\n<meta name=\"Robots\" content=\"NOINDEX, NOFOLLOW\">\n<title>Outlook</title>\n</head>\n<body class=\"owaLgnBdy\">\n\
<form action=\"/owa/auth.owa\" method=\"POST\" name=\"logonForm\" ENCTYPE=\"application/x-www-form-urlencoded\" autocomplete=\"off\">\n\
<input type=\"hidden\" name=\"destination\" value=\"{dest}\">\n<input type=\"hidden\" name=\"flags\" value=\"4\">\n<input type=\"hidden\" name=\"forcedownlevel\" value=\"0\">\n\
<div class=\"signInHeader\">Outlook</div>\n\
{msg}\n\
<div class=\"signInInputLabel\" id=\"userNameLabel\">Domain\\user name:</div>\n<div><input id=\"username\" name=\"username\" class=\"signInInputText\"/></div>\n\
<div class=\"signInInputLabel\" id=\"passwordLabel\">Password:</div>\n<div><input id=\"password\" name=\"password\" value=\"\" type=\"password\" class=\"signInInputText\"/></div>\n\
<div><input id=\"chkPrvt\" name=\"trusted\" value=\"4\" type=\"checkbox\" class=\"chk\" checked/> <span id=\"privateLabel\">Private computer</span></div>\n\
<input name=\"isUtf8\" value=\"1\" type=\"hidden\"/>\n\
<div class=\"signInEnter\"><input type=\"submit\" value=\"sign in\"/></div>\n</form>\n</body>\n</html>\n",
        dest = html_escape(&dest),
    );
    let mut resp = Response::new(Body::from(html));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-store"));
    // Lab: the form is also marked uncacheable for HTTP/1.0 caches.
    h.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    h.insert(header::EXPIRES, HeaderValue::from_static("-1"));
    h.insert("X-Frame-Options", HeaderValue::from_static("SAMEORIGIN"));
    resp
}

/// `FbaModule.CheckPostDestination`: a path, or an absolute URL, whose host is the request's host.
///
/// The host is the one a URL parser finds, as in the original (`Uri.TryCreate`, `Uri.Host`), never one cut out of the text: the
/// browser follows the redirect, and it reads `https://evil\@host/`, `/\evil`, `//evil/?://host/` and `http:/evil?://host/` as
/// the host `evil`. Tabs and line breaks, which a browser drops from a URL, are refused.
pub(crate) fn destination_ok(dest: &str, r: &Req) -> Option<String> {
    if dest.is_empty() || dest.chars().any(char::is_control) {
        return None;
    }
    let own = url::Url::parse(&format!("{}://{}/", r.scheme, r.host)).ok()?;
    let path = dest.starts_with('/');
    let target = if path { own.join(dest) } else { url::Url::parse(dest) }.ok()?;
    if !matches!(target.scheme(), "http" | "https") || target.host_str() != own.host_str() {
        return None;
    }
    Some(if path { format!("{}://{}{}", r.scheme, r.host, dest) } else { dest.to_owned() })
}

/// `POST /owa/auth.owa`.
///
/// `federated_only_oidc` (`[oidc] owa_only_oidc`, a non-Exchange add-on): a mailbox with the federated marker may not
/// use the forms logon at all; the answer is the one for a wrong password (`reason=2`), whatever the password.
pub async fn post(r: &Req, body: &[u8], federated_only_oidc: bool) -> Response {
    let mut f: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for (k, v) in form_urlencoded::parse(body) {
        f.entry(k.into_owned()).or_insert_with(|| v.into_owned());
    }
    // `HandleFbaAuthFormPost`: all four fields must be present, and the destination must be on this host.
    let (Some(user), Some(pass), Some(dest), Some(flags)) = (f.get("username"), f.get("password"), f.get("destination"), f.get("flags")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(dest) = destination_ok(dest, r) else { return StatusCode::BAD_REQUEST.into_response() };
    // The form's flags are the client's; the AD FS marker is set only by the federated sign-in.
    let flags: u32 = flags.trim().parse().unwrap_or(0) & !(session::FLAG_ADFS | session::FLAG_OIDC);
    if federated_only_oidc
        && let Ok(acct) = ex_auth::login_account(&r.state.store, user, r.state.default_domain().as_deref()).await
        && ex_auth::app_password::federated(&r.state.store, acct.id).await.map_or(true, |f| f.is_some())
    {
        tracing::info!(user = %acct.primary_address, "OWA forms logon refused: federated mailbox, owa_only_oidc is on");
        return redirect_to_logon(r, &dest, Reason::InvalidCredentials);
    }
    let creds = Credentials { username: user.clone(), password: pass.clone() };
    match ex_auth::authenticate_as(&r.state.store, &creds, r.state.default_domain().as_deref(), ex_auth::Via::new(ex_auth::AppProtocol::Owa, ex_http::proxy::current_client())).await {
        Ok(acct) => {
            let key = session::key(&r.state.config.data_dir);
            let tag = match session::current_tag(&r.state.store, &acct).await {
                Ok(t) => t,
                Err(e) => {
                    tracing::error!(error = %e, "store error during OWA logon");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            };
            let life = session::lifetime_secs(flags, r.state.config.owa.private_timeout_minutes, r.state.config.owa.public_timeout_minutes, false);
            let mut resp = redirect(StatusCode::FOUND, &dest.replace('\n', "%0A"));
            for (n, v) in session::issue(&key, acct.id, &tag, flags, life) {
                add_cookie(&mut resp, &format!("{n}={v}; path=/; secure; HttpOnly"));
            }
            resp
        }
        Err(ex_auth::AuthError::Unavailable) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        Err(ex_auth::AuthError::Store(e)) => {
            tracing::error!(error = %e, "store error during OWA logon");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(e) => {
            let client = ex_http::proxy::current_client().map_or_else(|| "-".to_owned(), |c| c.to_string());
            tracing::info!(user = %user, client = %client, error = %e, "OWA forms logon failed");
            redirect_to_logon(r, &dest, Reason::InvalidCredentials)
        }
    }
}

/// `GET /owa/logoff.owa`: cookies deleted, back to the logon page with `reason=1`.
pub async fn logoff(r: &Req) -> Response {
    // A session of the OpenID Connect sign-in also ends the provider's session (`end_session_endpoint`).
    if r.state.config.oidc.is_some()
        && let (Some(cadata), Some(ttl), Some(sig)) = (r.cookie("cadata"), r.cookie("cadataTTL"), r.cookie("cadataSig"))
        && session::parse(&r.key(), &cadata, &ttl, &sig).is_ok_and(|s| s.flags & session::FLAG_OIDC != 0)
        && let Some(url) = crate::oidc::logoff_url(r).await
    {
        let mut resp = redirect(StatusCode::FOUND, &url);
        delete_cookies(&mut resp);
        return resp;
    }
    let url = format!("{}://{}/owa/", r.scheme, r.host);
    redirect_to_logon(r, &url, Reason::Logoff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons() {
        assert_eq!(Reason::parse(Some("2")), Reason::InvalidCredentials);
        assert_eq!(Reason::parse(Some("9")), Reason::None);
        assert!(Reason::None.text().is_none());
    }
}
