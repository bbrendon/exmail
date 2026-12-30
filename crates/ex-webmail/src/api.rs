//! `/mail/api/v1`: the client's JSON API, shaped like Microsoft Graph's mail resources (internal to our client; no
//! promise of Graph compatibility).
//!
//! Order of checks on every request but the public ones (`GET /config`, `POST /session`): session (401), then the
//! CSRF token on anything but GET/HEAD (403), then the route (404/405). Every store call is scoped by the session's
//! `account_id`.
//!
//! Sign-in (`POST /session`) checks the password like OWA's forms logon (`ex_auth::authenticate_as` for OWA, the
//! same app-password and federated-mailbox rules, and `[oidc] owa_only_oidc`); `[webmail] oidc_only` refuses it
//! for every mailbox. It has no session to carry a CSRF
//! token, so it needs a JSON body (a cross-site form cannot send one without a CORS preflight, which is never
//! granted) and refuses a cross-site `Origin` / `Sec-Fetch-Site`.

use crate::session::{self, Session};
use crate::{calendar, categories, compose, conversations, events, focused, folders, junk, messages, people, search, settings, tasks};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::{Account, Folder, FolderRole};
use serde_json::{Value, json};

/// Largest sign-in body.
const MAX_LOGIN_BODY: usize = 8 << 10;
/// Largest user name or password.
const MAX_CREDENTIAL: usize = 1024;
/// `$top` default and ceiling.
const DEFAULT_TOP: usize = 100;
const MAX_TOP: usize = 1000;
pub(crate) const MAX_SKIP: usize = 100_000;

pub async fn handle(state: &AppState, parts: Parts, body: Body, rest: &str) -> Response {
    let method = parts.method.clone();
    match rest {
        "/v1/config" => {
            return match method {
                Method::GET | Method::HEAD => ok_json(config_json(state)),
                _ => method_not_allowed("GET, HEAD"),
            };
        }
        "/v1/session" if method == Method::POST => return login(state, &parts.headers, body).await,
        _ => {}
    }
    let token = session_cookie(&parts.headers);
    let sessions = session::sessions(&state.config.data_dir);
    let found = match token { Some(t) => sessions.lookup(&t).await.map(|s| (t, s)), None => None };
    let Some((token, s)) = found else {
        return unauthenticated();
    };
    let refused = match state.store.account_sign_in_refused(s.account_id).await {
        Ok(v) => v,
        Err(e) => return store_error(e),
    };
    let account = match state.store.account(s.account_id).await {
        Ok(a) => session::current_tag(&state.store, &a).await.map(|t| (a, t)),
        Err(e) => Err(e),
    };
    let account = match account {
        Ok((a, tag)) if !refused && tag == s.password_tag => a,
        Ok(_) | Err(ex_store::Error::NotFound) => {
            sessions.remove(&token).await;
            return unauthenticated();
        }
        Err(e) => return store_error(e),
    };
    // Web access turned off: everything is refused but signing out, which needs no CSRF token then (a client that
    // was refused from the start has none).
    if let Err(refused) = crate::access::require(state, account.id).await {
        if method == Method::DELETE && rest == "/v1/session" && same_origin(&parts.headers) {
            sessions.remove(&token).await;
            return signed_out(None);
        }
        return refused;
    }
    if method != Method::GET && method != Method::HEAD {
        let sent = parts.headers.get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or("");
        if !session::same_secret(sent, &s.csrf) {
            return error(StatusCode::FORBIDDEN, "ErrorInvalidCsrfToken", "The X-CSRF-Token header is missing or wrong.");
        }
    }
    let query = parts.uri.query().unwrap_or("");
    let mut segs: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
    // The signed-in user; `account` is the mailbox the request is about: `users/{address}` is `me` of another one.
    let actor = account;
    let account = if let ["v1", "users", address, ..] = segs[..] {
        let mailbox = match crate::mailboxes::open(state, &actor, address).await {
            Ok(a) => a,
            Err(r) => return r,
        };
        // After the right to open it: who has none learns nothing about its switches.
        tri!(crate::access::require(state, mailbox.id).await);
        segs.splice(1..3, ["me"]);
        mailbox
    } else {
        actor.clone()
    };
    // The search folder root is `searchfolders` or the number of the Finder folder the folder list gives it.
    if let ["v1", "me", "mailFolders", root, "childFolders", ..] = segs[..]
        && root.bytes().all(|b| b.is_ascii_digit())
        && crate::searchfolders::is_root(state, &account, root).await
    {
        segs[3] = "searchfolders";
    }
    match (segs.as_slice(), &method) {
        (["v1", "session"], &Method::GET) => ok_json(session_json(&account, &s)),
        (["v1", "session"], &Method::DELETE) => {
            // A session started by the identity provider: the client also visits the provider's logout.
            let logout = if sessions.is_oidc(&token).await { crate::oidc::logout_url(state).await } else { None };
            sessions.remove(&token).await;
            signed_out(logout)
        }
        (["v1", "session"], _) => method_not_allowed("GET, POST, DELETE"),
        (["v1", "me"], &Method::GET) => ok_json(user_json(&account)),
        (["v1", "me", "mailFolders"], &Method::GET) => folders(state, &account, None, query).await,
        (["v1", "me", "mailFolders", "searchfolders", "childFolders"], &Method::GET) => crate::searchfolders::list(state, &account).await,
        (["v1", "me", "mailFolders", "searchfolders", "childFolders"], &Method::POST) => crate::searchfolders::create(state, &account, body).await,
        (["v1", "me", "mailFolders", "searchfolders", "childFolders"], _) => method_not_allowed("GET, POST"),
        (["v1", "me", "mailFolders", "searchfolders", "childFolders", id], &Method::GET) => crate::searchfolders::get(state, &account, id).await,
        (["v1", "me", "mailFolders", "searchfolders", "childFolders", id], &Method::PATCH) => crate::searchfolders::update(state, &account, id, body).await,
        (["v1", "me", "mailFolders", "searchfolders", "childFolders", id], &Method::DELETE) => crate::searchfolders::delete(state, &account, id).await,
        (["v1", "me", "mailFolders", "searchfolders", "childFolders", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["v1", "me", "mailFolders", id], &Method::GET) => folder(state, &account, id).await,
        (["v1", "me", "mailFolders", id, "childFolders"], &Method::GET) => folders(state, &account, Some(id), query).await,
        (["v1", "me", "mailFolders", id, "messages"], &Method::GET) => messages::list(state, &account, id, query, &parts.headers).await,
        (["v1", "me", "mailFolders", id, "conversations"], &Method::GET) => conversations::list(state, &account, id, query).await,
        (["v1", "me", "mailFolders", _, "conversations"], _) => method_not_allowed("GET"),
        (["v1", "me", "conversations", id, "messages"], &Method::GET) => conversations::messages(state, &account, id, query).await,
        (["v1", "me", "conversations", _, "messages"], _) => method_not_allowed("GET"),
        (["v1", "me", "conversations", id, "ignore"], &Method::POST) => conversations::ignore(state, &account, id, body).await,
        (["v1", "me", "conversations", _, "ignore"], _) => method_not_allowed("POST"),
        (["v1", "me", "mailFolders"], &Method::POST) => folders::create(state, &account, None, body).await,
        (["v1", "me", "mailFolders", id, "childFolders"], &Method::POST) => folders::create(state, &account, Some(id), body).await,
        (["v1", "me", "mailFolders", id], &Method::PATCH) => folders::rename(state, &account, id, body).await,
        (["v1", "me", "mailFolders", id], &Method::DELETE) => folders::delete(state, &account, id).await,
        (["v1", "me", "mailFolders", id, "move"], &Method::POST) => folders::move_to(state, &account, id, body).await,
        (["v1", "me", "mailFolders", id, "markAllAsRead"], &Method::POST) => folders::mark_all_read(state, &account, id).await,
        (["v1", "me", "mailFolders", id, "empty"], &Method::POST) => folders::empty(state, &account, id).await,
        (["v1", "me", "mailFolders", id, "permissions", rest @ ..], _) => crate::sharing::mail_folder_route(state, &actor, &account, id, rest, &method, body).await,
        (["v1", "me", "mailFolders", _, "move" | "markAllAsRead" | "empty"], _) => method_not_allowed("POST"),
        (["v1", "me", "mailFolders"] | ["v1", "me", "mailFolders", _, "childFolders"], _) => method_not_allowed("GET, POST"),
        (["v1", "me", "mailFolders", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["v1", "me", "messages"], &Method::GET) => search::search(state, &account, None, query, &parts.headers).await,
        (["v1", "me", "attachments"], &Method::GET) => search::search_files(state, &account, query, &parts.headers).await,
        (["v1", "me", "attachments"], _) => method_not_allowed("GET"),
        (["v1", "me", "messages"], &Method::POST) => compose::create(state, &actor, &account, body).await,
        (["v1", "me", "messages"], _) => method_not_allowed("GET, POST"),
        (["v1", "me", "sendMail"], &Method::POST) => compose::send_mail(state, &actor, &account, body).await,
        (["v1", "me", "sendMail"], _) => method_not_allowed("POST"),
        (["v1", "me", "messages", id], &Method::GET) => messages::get(state, &account, id).await,
        (["v1", "me", "messages", id], &Method::PATCH) => compose::patch(state, &actor, &account, id, body).await,
        (["v1", "me", "messages", id], &Method::DELETE) => messages::delete(state, &account, id).await,
        (["v1", "me", "messages", _], _) => method_not_allowed("GET, PATCH, DELETE"),
        (["v1", "me", "messages", id, "move"], &Method::POST) => messages::move_to(state, &account, id, body).await,
        (["v1", "me", "messages", _, "move"], _) => method_not_allowed("POST"),
        (["v1", "me", "messages", id, "copy"], &Method::POST) => messages::copy_to(state, &account, id, body).await,
        (["v1", "me", "messages", _, "copy"], _) => method_not_allowed("POST"),
        (["v1", "me", "messages", id, "retentionPolicy"], &Method::GET) => crate::retention::message(state, &account, id).await,
        (["v1", "me", "messages", id, "retentionPolicy"], &Method::POST) => crate::retention::assign_message(state, &account, id, body).await,
        (["v1", "me", "messages", _, "retentionPolicy"], _) => method_not_allowed("GET, POST"),
        (["v1", "me", "mailFolders", id, "retentionPolicy"], &Method::GET) => crate::retention::folder(state, &account, id).await,
        (["v1", "me", "mailFolders", id, "retentionPolicy"], &Method::POST) => crate::retention::assign_folder(state, &account, id, body).await,
        (["v1", "me", "mailFolders", _, "retentionPolicy"], _) => method_not_allowed("GET, POST"),
        (["v1", "me", "messages", id, "$value"], &Method::GET) => messages::mime_value(state, &account, id, query).await,
        (["v1", "me", "messages", _, "$value"], _) => method_not_allowed("GET"),
        (["v1", "me", "messages", id, which @ ("markAsJunk" | "markAsNotJunk")], &Method::POST) => junk::mark(state, &account, id, *which == "markAsJunk").await,
        (["v1", "me", "messages", _, "markAsJunk" | "markAsNotJunk"], _) => method_not_allowed("POST"),
        (["v1", "me", "messages", id, "send"], &Method::POST) => compose::send(state, &actor, &account, id, body).await,
        (["v1", "me", "messages", id, "sendReadReceipt"], &Method::POST) => crate::receipts::answer(state, &actor, &account, id, body).await,
        (["v1", "me", "messages", _, "sendReadReceipt"], _) => method_not_allowed("POST"),
        (["v1", "me", "messages", id, which @ ("createReply" | "createReplyAll" | "createForward")], &Method::POST) => compose::create_answer(state, &actor, &account, id, which, &parts.headers, body).await,
        (["v1", "me", "messages", _, "send" | "createReply" | "createReplyAll" | "createForward"], _) => method_not_allowed("POST"),
        (["v1", "me", "messages", id, "attachments"], &Method::GET) => messages::attachments(state, &account, id).await,
        (["v1", "me", "messages", id, "attachments"], &Method::POST) => compose::add_attachment(state, &actor, &account, id, body).await,
        (["v1", "me", "messages", _, "attachments"], _) => method_not_allowed("GET, POST"),
        (["v1", "me", "messages", id, "attachments", aid], &Method::DELETE) => compose::delete_attachment(state, &account, id, aid).await,
        (["v1", "me", "messages", _, "attachments", _], _) => method_not_allowed("DELETE"),
        (["v1", "me", "messages", id, "attachments", aid, "$value"], &Method::GET) => messages::attachment_value(state, &account, id, aid).await,
        (["v1", "me", "messages", _, "attachments", _, "$value"], _) => method_not_allowed("GET"),
        // `me/notifications` is how the event stream of another mailbox is named (`users/{address}/notifications`).
        (["v1", "events"] | ["v1", "me", "notifications"], &Method::GET) => events::stream(state, &actor, &account, token).await,
        (["v1", "events"] | ["v1", "me", "notifications"], _) => method_not_allowed("GET"),
        (["v1", "mailboxes"], &Method::GET) => crate::mailboxes::list(state, &actor).await,
        (["v1", "mailboxes"], _) => method_not_allowed("GET"),
        (["v1", "sendAs"], &Method::GET) => crate::mailboxes::send_addresses(state, &actor).await,
        (["v1", "sendAs"], _) => method_not_allowed("GET"),
        (["v1", "me", rest @ ..], _) if crate::viewconfig::claims(rest) => crate::viewconfig::route(state, &account, rest[1], &method, body).await,
        (["v1", "me", rest @ ..], _) if crate::sweep::claims(rest) => crate::sweep::route(state, &account, rest, &method, body).await,
        (["v1", "me", rest @ ..], _) if categories::claims(rest) => categories::route(state, &account, rest, &method, body).await,
        (["v1", "me", rest @ ..], _) if focused::claims(rest) => focused::route(state, &account, rest, &method, body).await,
        (["v1", "me", rest @ ..], _) if crate::account::claims(rest) => crate::account::route(state, &actor, &account, rest, &method, body).await,
        (["v1", "me", rest @ ..], _) if settings::claims(rest) => settings::route(state, &account, rest, &method, &parts.headers, query, body).await,
        (["v1", "me", rest @ ..], _) if calendar::claims(rest) => calendar::route(state, &actor, &account, rest, &method, &parts.headers, query, body).await,
        (["v1", "me", rest @ ..], _) if crate::contactlists::claims(rest) => crate::contactlists::route(state, &account, rest, &method, query, body).await,
        (["v1", "me", rest @ ..], _) if people::claims(rest) => people::route(state, &account, rest, &method, query, body).await,
        (["v1", "me", rest @ ..], _) if tasks::claims(rest) => tasks::route(state, &account, rest, &method, query, body).await,
        (["v1", "me"] | ["v1", "me", "mailFolders", _, "messages"], _) => method_not_allowed("GET"),
        _ => error(StatusCode::NOT_FOUND, "ResourceNotFound", "Unknown resource."),
    }
}

// ---------------------------------------------------------------------------------------------- responses

pub(crate) fn ok_json(v: Value) -> Response {
    let mut r = Response::new(Body::from(v.to_string()));
    r.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    r
}

/// `GET /v1/config`: public settings of the sign-in page.
fn config_json(state: &AppState) -> Value {
    let w = &state.config.webmail;
    let mut v = json!({ "productName": w.product_name, "passwordLogin": !w.oidc_only });
    if crate::oidc::enabled(state) {
        v["oidc"] = json!({ "name": w.oidc_name, "loginUrl": crate::oidc::LOGIN_PATH });
    }
    v
}

/// Graph's error shape: `{"error":{"code":..,"message":..}}`.
pub(crate) fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let mut r = ok_json(json!({ "error": { "code": code, "message": message } }));
    *r.status_mut() = status;
    r
}

/// No `WWW-Authenticate`: a challenge would make the browser show its own sign-in dialog.
pub(crate) fn unauthenticated() -> Response {
    error(StatusCode::UNAUTHORIZED, "InvalidAuthenticationToken", "Sign-in required.")
}

pub(crate) fn method_not_allowed(allow: &'static str) -> Response {
    let mut r = error(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", "Method not allowed.");
    r.headers_mut().insert(header::ALLOW, HeaderValue::from_static(allow));
    r
}

pub(crate) fn store_error(e: ex_store::Error) -> Response {
    tracing::error!(error = %e, "store error in the web mail API");
    error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "Internal error.")
}

fn set_cookie(r: &mut Response, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
}

/// The answer of a sign-out: the cookie is cleared.
fn signed_out(logout: Option<String>) -> Response {
    let mut r = match logout {
        Some(url) => ok_json(json!({ "logoutUrl": url })),
        None => StatusCode::NO_CONTENT.into_response(),
    };
    set_cookie(&mut r, &format!("{}=; Path=/mail/; Max-Age=0; HttpOnly; Secure; SameSite=Strict", session::COOKIE));
    r
}

fn user_json(a: &Account) -> Value {
    json!({
        "id": a.id.to_string(),
        "displayName": a.display_name,
        "mail": a.primary_address,
        "userPrincipalName": a.primary_address,
    })
}

fn session_json(a: &Account, s: &Session) -> Value {
    json!({ "csrfToken": s.csrf, "user": user_json(a) })
}

// ---------------------------------------------------------------------------------------------- session

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(n, _)| *n == session::COOKIE)
        .map(|(_, v)| v.trim().to_owned())
        .filter(|v| !v.is_empty() && v.len() <= 128)
}

/// The request comes from our own pages: `Sec-Fetch-Site` (when sent) is same-origin, and `Origin` (when sent)
/// names the host the request was sent to.
fn same_origin(headers: &HeaderMap) -> bool {
    let get = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    if let Some(site) = get("sec-fetch-site")
        && !matches!(site, "same-origin" | "none")
    {
        return false;
    }
    match get("origin") {
        None => true,
        Some(origin) => {
            let host = get(header::HOST.as_str()).unwrap_or("");
            origin.split_once("://").is_some_and(|(_, h)| !host.is_empty() && h.trim_end_matches('/').eq_ignore_ascii_case(host))
        }
    }
}

/// `POST /mail/api/v1/session` with `{"username":..,"password":..}`.
async fn login(state: &AppState, headers: &HeaderMap, body: Body) -> Response {
    // `[webmail] oidc_only`: refused before the credentials are read, so the answer says nothing about them.
    if state.config.webmail.oidc_only {
        tracing::info!(client = ?ex_http::proxy::current_client(), "web mail password sign-in refused: oidc_only is on");
        return error(StatusCode::FORBIDDEN, "PasswordLoginDisabled", "Sign-in with a password is turned off.");
    }
    let json_body = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"));
    if !json_body {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "UnsupportedMediaType", "Send the credentials as application/json.");
    }
    if !same_origin(headers) {
        return error(StatusCode::FORBIDDEN, "ErrorCrossSiteRequest", "Cross-site sign-in refused.");
    }
    let Ok(bytes) = axum::body::to_bytes(body, MAX_LOGIN_BODY).await else {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "RequestTooLarge", "Request body too large.");
    };
    let creds: Option<(String, String)> = serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| {
        let u = v.get("username")?.as_str()?.trim().to_owned();
        let p = v.get("password")?.as_str()?.to_owned();
        (!u.is_empty() && u.len() <= MAX_CREDENTIAL && p.len() <= MAX_CREDENTIAL).then_some((u, p))
    });
    let Some((username, password)) = creds else {
        return error(StatusCode::BAD_REQUEST, "BadRequest", "username and password are required.");
    };
    let bad_credentials = || error(StatusCode::UNAUTHORIZED, "InvalidCredentials", "The user name or password is incorrect.");
    let store = &state.store;
    // `[oidc] owa_only_oidc`: a federated mailbox signs in only through the identity provider, as on OWA's forms logon.
    if state.config.oidc.as_ref().is_some_and(|o| o.owa_only_oidc)
        && let Ok(acct) = ex_auth::login_account(store, &username, state.default_domain().as_deref()).await
        && ex_auth::app_password::federated(store, acct.id).await.map_or(true, |f| f.is_some())
    {
        tracing::info!(user = %acct.primary_address, "web mail sign-in refused: federated mailbox, owa_only_oidc is on");
        return bad_credentials();
    }
    let creds = ex_auth::Credentials { username, password };
    let via = ex_auth::Via::new(ex_auth::AppProtocol::Owa, ex_http::proxy::current_client());
    match ex_auth::authenticate_as(store, &creds, state.default_domain().as_deref(), via).await {
        Ok(acct) => {
            // Only after the password was right.
            tri!(crate::access::require(state, acct.id).await);
            let tag = match session::current_tag(store, &acct).await {
                Ok(t) => t,
                Err(e) => return store_error(e),
            };
            let Some((token, csrf)) = session::sessions(&state.config.data_dir).create(acct.id, tag).await else {
                tracing::error!("no random numbers for a web mail session");
                return error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "Internal error.");
            };
            let s = Session { account_id: acct.id, csrf, password_tag: tag };
            let mut r = ok_json(session_json(&acct, &s));
            set_cookie(&mut r, &format!("{}={token}; Path=/mail/; HttpOnly; Secure; SameSite=Strict", session::COOKIE));
            r
        }
        Err(ex_auth::AuthError::Unavailable) => {
            let mut r = error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The directory cannot be reached.");
            r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
            r
        }
        Err(ex_auth::AuthError::Store(e)) => store_error(e),
        Err(e) => {
            tracing::info!(user = %creds.username, client = ?ex_http::proxy::current_client(), error = %e, "web mail sign-in failed");
            bad_credentials()
        }
    }
}

// ---------------------------------------------------------------------------------------------- mail folders

/// Paging parameters: `$top` (1.., capped at [`MAX_TOP`]) and `$skip` (0..=[`MAX_SKIP`]). Others are ignored.
fn paging(query: &str) -> Result<(usize, usize), Response> {
    paging_with(query, DEFAULT_TOP, MAX_TOP)
}

/// [`paging`] with another default and ceiling of `$top`.
pub(crate) fn paging_with(query: &str, default_top: usize, max_top: usize) -> Result<(usize, usize), Response> {
    let (mut top, mut skip) = (None, None);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let k = percent_encoding::percent_decode_str(k).decode_utf8_lossy();
        let slot = match k.as_ref() {
            "$top" => &mut top,
            "$skip" => &mut skip,
            _ => continue,
        };
        let v = percent_encoding::percent_decode_str(v).decode_utf8_lossy();
        let n: usize = match v.trim().parse() {
            Ok(n) if v.trim().len() <= 9 => n,
            _ => return Err(error(StatusCode::BAD_REQUEST, "BadRequest", &format!("Invalid value for {k}."))),
        };
        slot.get_or_insert(n);
    }
    let top = match top {
        None => default_top,
        Some(0) => return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "$top must be at least 1.")),
        Some(n) => n.min(max_top),
    };
    let skip = skip.unwrap_or(0);
    if skip > MAX_SKIP {
        return Err(error(StatusCode::BAD_REQUEST, "BadRequest", "$skip is too large."));
    }
    Ok((top, skip))
}

/// A folder the client lists: visible mail folders below the top of the information store (Graph's mailFolders do
/// not include the calendar, contacts or tasks folders, nor hidden ones).
pub(crate) fn is_listed(f: &Folder) -> bool {
    let mail_class = f.folder_class.is_empty() || f.folder_class.eq_ignore_ascii_case("IPF.Note") || f.folder_class.to_ascii_lowercase().starts_with("ipf.note.");
    !f.deleted && !f.hidden && f.special.is_none() && !matches!(f.role.0, Some(FolderRole::Root | FolderRole::MsgFolderRoot)) && mail_class
}

pub(crate) struct Tree {
    pub(crate) root: Option<Folder>,
    pub(crate) listed: Vec<Folder>,
}

pub(crate) async fn tree(state: &AppState, account: &Account) -> Result<Tree, Response> {
    let all = state.store.folders(account.id).await.map_err(store_error)?;
    let root = all.iter().find(|f| f.role.0 == Some(FolderRole::MsgFolderRoot)).cloned();
    let listed = all.into_iter().filter(is_listed).collect();
    Ok(Tree { root, listed })
}

impl Tree {
    /// A folder by id or well-known name (`inbox`, `msgfolderroot`, ...).
    pub(crate) fn find(&self, id: &str) -> Option<&Folder> {
        let by_name = |f: &&Folder| f.role.0.is_some_and(|r| r.as_str().eq_ignore_ascii_case(id));
        let by_id = |f: &&Folder| id.parse::<i64>().is_ok_and(|n| n == f.id);
        self.root.iter().chain(self.listed.iter()).find(|f| by_id(f) || by_name(f))
    }

    pub(crate) fn children(&self, parent: i64) -> impl Iterator<Item = &Folder> {
        self.listed.iter().filter(move |f| f.parent_id == Some(parent))
    }
}

pub(crate) async fn folder_json(state: &AppState, account: &Account, tree: &Tree, f: &Folder) -> Result<Value, Response> {
    let counts = state.store.folder_counts(account.id, f.id).await.map_err(store_error)?;
    // Unread messages classified Other (the Other tab's count); the Inbox only.
    let unread_other = if f.role.0 == Some(FolderRole::Inbox) { state.store.count_unread_other(account.id, f.id).await.map_err(store_error)? } else { 0 };
    Ok(json!({
        "id": f.id.to_string(),
        "displayName": f.display_name,
        "parentFolderId": f.parent_id.map(|p| p.to_string()),
        "childFolderCount": tree.children(f.id).count(),
        "unreadItemCount": counts.unread,
        "unreadOtherItemCount": unread_other,
        "totalItemCount": counts.total,
        "sizeInBytes": counts.size,
        "isHidden": false,
        "wellKnownName": f.role.0.map(FolderRole::as_str),
    }))
}

/// `GET /me/mailFolders` (children of the top of the information store) or `/me/mailFolders/{id}/childFolders`.
async fn folders(state: &AppState, account: &Account, parent: Option<&str>, query: &str) -> Response {
    let (top, skip) = match paging(query) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let tree = match tree(state, account).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let parent_id = match parent {
        None => tree.root.as_ref().map(|r| r.id),
        Some(id) => match tree.find(id) {
            Some(f) => Some(f.id),
            None => return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder does not exist."),
        },
    };
    let children: Vec<&Folder> = parent_id.map(|p| tree.children(p).collect()).unwrap_or_default();
    let mut value = Vec::new();
    for f in children.iter().skip(skip).take(top) {
        match folder_json(state, account, &tree, f).await {
            Ok(v) => value.push(v),
            Err(r) => return r,
        }
    }
    if parent.is_none() && skip == 0 {
        // Graph lists `searchfolders` below the top of the information store (here only when the user has search folders).
        if let Some(e) = crate::searchfolders::root_entry(state, account, parent_id).await {
            value.push(e);
        }
    }
    let mut body = json!({ "value": value });
    if skip + top < children.len() {
        let base = match parent {
            None => "/mail/api/v1/me/mailFolders".to_owned(),
            Some(_) => format!("/mail/api/v1/me/mailFolders/{}/childFolders", parent_id.unwrap_or_default()),
        };
        body["@odata.nextLink"] = json!(format!("{base}?$top={top}&$skip={}", skip + top));
    }
    ok_json(body)
}

/// `GET /me/mailFolders/{id}`.
async fn folder(state: &AppState, account: &Account, id: &str) -> Response {
    let tree = match tree(state, account).await {
        Ok(t) => t,
        Err(r) => return r,
    };
    let Some(f) = tree.find(id) else {
        if crate::searchfolders::is_search_folder(state, account, id).await {
            return crate::searchfolders::get(state, account, id).await;
        }
        return error(StatusCode::NOT_FOUND, "ErrorItemNotFound", "The folder does not exist.");
    };
    match folder_json(state, account, &tree, f).await {
        Ok(v) => ok_json(v),
        Err(r) => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_is_bounded() {
        assert_eq!(paging("").ok(), Some((DEFAULT_TOP, 0)));
        assert_eq!(paging("$top=5&$skip=10").ok(), Some((5, 10)));
        assert_eq!(paging("%24top=7&$select=x").ok(), Some((7, 0)));
        assert_eq!(paging("$top=999999").ok(), Some((MAX_TOP, 0)));
        for bad in ["$top=0", "$top=-1", "$top=x", "$skip=100001", "$skip=99999999999999999999", "$top="] {
            assert!(paging(bad).is_err(), "{bad}");
        }
    }
}
