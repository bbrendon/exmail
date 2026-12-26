//! MAPI over HTTP transport (MS-OXCMAPIHTTP): request routing, X-headers, cookies, the PROCESSING / PENDING /
//! DONE response framing, and the request types of the EMSMDB and NSPI endpoints.
//!
//! Responses are `200 OK` with an `X-ResponseCode` header except for authentication failures (401) and an
//! unknown path (404). Execute and NotificationWait stream (chunked) so keep-alive PENDING lines can be sent
//! while the request runs; every other request type answers with a complete body.

use crate::session::{Endpoint, SESSIONS, SESSION_TIMEOUT, Session, SessionError};
use crate::{aux, ext, nspi, rop::EmsmdbSession, wire};
use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use ex_http::AppState;
use ex_store::Account;
use std::{
    collections::HashMap,
    convert::Infallible,
    future::Future,
    sync::{Arc, atomic::{AtomicU64, Ordering}},
    time::{Duration, Instant},
};
use wire::{Reader, WireError, Writer};

/// `X-ServerApplication`: the build of Exchange Server Subscription Edition the lab runs (and the decompiled code is).
pub const SERVER_APPLICATION: &str = "Exchange/15.02.2562.057";
pub const CONTENT_TYPE: &str = "application/mapi-http";
/// Largest request body accepted.
pub const MAX_BODY: usize = 4 << 20;
/// Interval between keep-alive PENDING lines (`X-PendingPeriod`).
pub const PENDING_PERIOD: Duration = Duration::from_millis(15_000);

pub const COOKIE_CONTEXT: &str = "MapiContext";
pub const COOKIE_SEQUENCE: &str = "MapiSequence";
pub const COOKIE_SID: &str = "sid";

/// How long NotificationWait holds a request before answering "no event" (MS-OXCMAPIHTTP allows up to 5 min).
static NOTIFICATION_HOLD_MS: AtomicU64 = AtomicU64::new(30_000);

/// Changes the NotificationWait hold time (tests use a few milliseconds).
pub fn set_notification_hold(d: Duration) {
    NOTIFICATION_HOLD_MS.store(d.as_millis().min(u64::MAX as u128) as u64, Ordering::Relaxed);
}

/// `X-ResponseCode` values (MS-OXCMAPIHTTP 2.2.3.3.3).
pub mod code {
    pub const SUCCESS: u32 = 0;
    pub const UNKNOWN_FAILURE: u32 = 1;
    pub const INVALID_VERB: u32 = 2;
    pub const INVALID_PATH: u32 = 3;
    pub const INVALID_HEADER: u32 = 4;
    pub const INVALID_REQUEST_TYPE: u32 = 5;
    pub const MISSING_HEADER: u32 = 7;
    pub const TOO_LARGE: u32 = 9;
    pub const CONTEXT_NOT_FOUND: u32 = 10;
    pub const INVALID_REQUEST_BODY: u32 = 12;
    pub const MISSING_COOKIE: u32 = 13;
    pub const INVALID_SEQUENCE: u32 = 15;
}

/// Per-request facts echoed in every response.
struct Ctx {
    endpoint: Endpoint,
    request_type: String,
    request_id: String,
    client_info: Option<String>,
    started: Instant,
    started_utc: DateTime<Utc>,
}

/// What a request type handler produced.
struct Reply {
    /// Body after the meta-tags.
    body: Vec<u8>,
    /// `Set-Cookie` header values.
    cookies: Vec<String>,
}

type HandlerResult = Result<Reply, u32>;

/// Entry point for `/mapi/emsmdb` and `/mapi/nspi`.
pub async fn handle(state: AppState, req: Request) -> Response {
    let path = req.uri().path().trim_end_matches('/').to_ascii_lowercase();
    let endpoint = match path.as_str() {
        "/mapi/emsmdb" => Endpoint::Emsmdb,
        "/mapi/nspi" => Endpoint::Nspi,
        _ => return plain_failure(StatusCode::NOT_FOUND, "-", "-", code::INVALID_PATH),
    };
    let account = match state.authenticate(req.headers()).await {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    SESSIONS.sweep();

    match *req.method() {
        Method::GET => return status_page(endpoint, &state),
        Method::POST => {}
        _ => return plain_failure(StatusCode::OK, "-", "-", code::INVALID_VERB),
    }

    let headers = req.headers().clone();
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_owned());
    let (Some(request_type), Some(request_id)) = (get("x-requesttype"), get("x-requestid")) else {
        return plain_failure(
            StatusCode::OK,
            get("x-requesttype").as_deref().unwrap_or("-"),
            get("x-requestid").as_deref().unwrap_or("-"),
            code::MISSING_HEADER,
        );
    };
    let ctx = Ctx {
        endpoint,
        request_type,
        request_id,
        client_info: get("x-clientinfo").filter(|c| c.len() <= 256),
        started: Instant::now(),
        started_utc: Utc::now(),
    };
    if ctx.request_id.len() > 256 || ctx.request_type.len() > 64 {
        return failure(&ctx, code::INVALID_HEADER);
    }
    let Some(kind) = RequestType::parse(endpoint, &ctx.request_type) else {
        return failure(&ctx, code::INVALID_REQUEST_TYPE);
    };
    let cookies = parse_cookies(&headers);
    let body = match axum::body::to_bytes(req.into_body(), MAX_BODY).await {
        Ok(b) => b,
        Err(_) => return failure(&ctx, code::TOO_LARGE),
    };
    dispatch(&state, &ctx, kind, &account, &cookies, &body).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestType {
    Connect,
    Execute,
    Disconnect,
    NotificationWait,
    Ping,
    Dummy,
    Bind,
    Unbind,
    GetMailboxUrl,
    GetAddressBookUrl,
    /// Any other address-book request type: answered from the directory (see `gal`).
    Nspi(crate::gal::Op),
}

impl RequestType {
    fn parse(endpoint: Endpoint, s: &str) -> Option<Self> {
        let is = |n: &str| s.eq_ignore_ascii_case(n);
        if is("PING") {
            return Some(Self::Ping);
        }
        match endpoint {
            Endpoint::Emsmdb => [
                ("Connect", Self::Connect),
                ("Execute", Self::Execute),
                ("Disconnect", Self::Disconnect),
                ("NotificationWait", Self::NotificationWait),
                ("Dummy", Self::Dummy),
            ]
            .into_iter()
            .find(|(n, _)| is(n))
            .map(|(_, k)| k),
            Endpoint::Nspi => [
                ("Bind", Self::Bind),
                ("Unbind", Self::Unbind),
                ("GetMailboxUrl", Self::GetMailboxUrl),
                ("GetAddressBookUrl", Self::GetAddressBookUrl),
            ]
            .into_iter()
            .find(|(n, _)| is(n))
            .map(|(_, k)| k)
            .or_else(|| crate::gal::Op::parse(s).map(Self::Nspi)),
        }
    }
}

async fn dispatch(state: &AppState, ctx: &Ctx, kind: RequestType, account: &Account, cookies: &HashMap<String, String>, body: &[u8]) -> Response {
    use RequestType::*;
    let identity = || crate::ids::MailboxIdentity::new(account.id, &account.primary_address, &account.display_name, &state.config.hostname);
    let hostname = state.config.hostname.as_str();
    tracing::debug!(request_type = ?kind, mailbox = %account.primary_address, "MAPI request");

    match kind {
        Dummy => done(ctx, Ok(Reply { body: Vec::new(), cookies: Vec::new() })),
        Ping => {
            // Refreshes the session when the client sent valid cookies; no session is required.
            if let Some(s) = cookies.get(COOKIE_CONTEXT).and_then(|id| SESSIONS.lookup(id, ctx.endpoint, account.id).ok()) {
                s.touch();
            }
            done(ctx, Ok(Reply { body: Vec::new(), cookies: Vec::new() }))
        }
        Connect | Bind => {
            // The mailbox's `MAPIEnabled`, asked when a session is made (RpcDispatch.ValidateConnectedClient,
            // NspiContext.Bind); open sessions are not asked again. A failed read fails the request.
            let mapi = match ex_directory::casmailbox::load(&state.store, account.id).await {
                Ok(s) => s.mapi,
                Err(e) => {
                    tracing::error!(error = %e, "protocol switches");
                    return failure(ctx, code::UNKNOWN_FAILURE);
                }
            };
            if kind == Connect {
                done(ctx, connect(state, ctx, account, cookies, body, mapi))
            } else {
                done(ctx, bind(state, ctx, account, cookies, body, mapi))
            }
        }
        GetMailboxUrl | GetAddressBookUrl => {
            let path = if kind == GetMailboxUrl { "/mapi/emsmdb/" } else { "/mapi/nspi/" };
            done(ctx, nspi::parse_url_request(body).map(|_| plain_reply(nspi::url_response(hostname, path, &identity()))).map_err(|_| code::INVALID_REQUEST_BODY))
        }
        Disconnect | Unbind => {
            let parsed = if kind == Disconnect { parse_disconnect(body) } else { nspi::parse_unbind(body) };
            if parsed.is_err() {
                return failure(ctx, code::INVALID_REQUEST_BODY);
            }
            let sess = match sequenced_session(ctx, account, cookies) {
                Ok(s) => s,
                Err(c) => return failure(ctx, c),
            };
            let resp_body = if kind == Disconnect { disconnect_response() } else { nspi::unbind_response() };
            SESSIONS.destroy(&sess.id);
            sess.end_sequence();
            done(ctx, Ok(Reply { body: resp_body, cookies: expired_cookies(ctx.endpoint) }))
        }
        Execute => {
            let req = match parse_execute(body) {
                Ok(r) => r,
                Err(_) => return failure(ctx, code::INVALID_REQUEST_BODY),
            };
            let sess = match sequenced_session(ctx, account, cookies) {
                Ok(s) => s,
                Err(c) => return failure(ctx, c),
            };
            let st = state.clone();
            let s2 = sess.clone();
            let started = ctx.started;
            let work = async move {
                let out = run_execute(&s2, &st, req, started).await;
                s2.end_sequence();
                out
            };
            streaming(ctx, &session_cookies(&sess), work)
        }
        NotificationWait => {
            if parse_notification_wait(body).is_err() {
                return failure(ctx, code::INVALID_REQUEST_BODY);
            }
            let sess = match plain_session(ctx, account, cookies) {
                Ok(s) => s,
                Err(c) => return failure(ctx, c),
            };
            sess.touch();
            let s2 = sess.clone();
            let work = async move {
                let pending = s2.notify.wait(Duration::from_millis(NOTIFICATION_HOLD_MS.load(Ordering::Relaxed))).await;
                s2.touch();
                // StatusCode, ErrorCode, EventPending.
                let mut w = Writer::new();
                w.u32(0).u32(0).u32(u32::from(pending));
                nspi::write_empty_aux(&mut w);
                (code::SUCCESS, w.into_vec())
            };
            // A sequence cookie here would be the one current when the wait began:
            // the client applies it when the wait ends and its next Execute fails with InvalidSequence.
            streaming(ctx, &context_cookies(&sess), work)
        }
        Nspi(op) => {
            let sess = match sequenced_session(ctx, account, cookies) {
                Ok(s) => s,
                Err(c) => return failure(ctx, c),
            };
            let gal = crate::gal::Gal::load(state, 1252).await;
            let result = gal.handle(op, body);
            sess.end_sequence();
            done(ctx, result.map(|b| Reply { body: b, cookies: session_cookies(&sess) }).map_err(|_| code::INVALID_REQUEST_BODY))
        }
    }
}

fn plain_reply(body: Vec<u8>) -> Reply {
    Reply { body, cookies: Vec::new() }
}

// ---- sessions -------------------------------------------------------------------------------------------

fn session_from_cookie(ctx: &Ctx, account: &Account, cookies: &HashMap<String, String>) -> Result<Arc<Session>, u32> {
    let id = cookies.get(COOKIE_CONTEXT).ok_or(code::MISSING_COOKIE)?;
    SESSIONS.lookup(id, ctx.endpoint, account.id).map_err(|_| code::CONTEXT_NOT_FOUND)
}

/// The session of the request, without sequence validation (NotificationWait).
fn plain_session(ctx: &Ctx, account: &Account, cookies: &HashMap<String, String>) -> Result<Arc<Session>, u32> {
    session_from_cookie(ctx, account, cookies)
}

/// The session of the request after validating (and rotating) the sequence cookie. The caller must call
/// `end_sequence` when it is done.
fn sequenced_session(ctx: &Ctx, account: &Account, cookies: &HashMap<String, String>) -> Result<Arc<Session>, u32> {
    let sess = session_from_cookie(ctx, account, cookies)?;
    let presented = cookies.get(COOKIE_SEQUENCE).ok_or(code::MISSING_COOKIE)?;
    sess.begin_sequence(presented).map_err(|e| match e {
        SessionError::InvalidSequence => code::INVALID_SEQUENCE,
        SessionError::ContextNotFound => code::CONTEXT_NOT_FOUND,
    })?;
    Ok(sess)
}

/// The cookies describing a session in its current state.
fn session_cookies(s: &Session) -> Vec<String> {
    let expires = (Utc::now() + chrono::Duration::from_std(SESSION_TIMEOUT).unwrap_or_default()).format("%a, %d %b %Y %H:%M:%S GMT");
    // The context and sequence cookies are scoped to the endpoint (/mapi/emsmdb, /mapi/nspi); with one shared
    // path an address-book Bind would overwrite the cookies of the mailbox session.
    let path = s.endpoint.path();
    let attrs = |name: &str, value: &str| format!("{name}={value}; Path={path}; Expires={expires}; HttpOnly; Secure");
    vec![attrs(COOKIE_CONTEXT, &s.id), attrs(COOKIE_SEQUENCE, &s.next_sequence()), attrs(COOKIE_SID, &s.sid)]
}

/// The cookies of a request that does not take part in the sequence (NotificationWait): no MapiSequence.
fn context_cookies(s: &Session) -> Vec<String> {
    session_cookies(s).into_iter().filter(|c| !c.starts_with(&format!("{COOKIE_SEQUENCE}="))).collect()
}

fn expired_cookies(endpoint: Endpoint) -> Vec<String> {
    let path = endpoint.path();
    [COOKIE_CONTEXT, COOKIE_SEQUENCE, COOKIE_SID]
        .iter()
        .map(|n| format!("{n}=; Path={path}; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=0; HttpOnly; Secure"))
        .collect()
}

fn parse_cookies(headers: &HeaderMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for v in headers.get_all(header::COOKIE) {
        let Ok(v) = v.to_str() else { continue };
        for part in v.split(';') {
            if let Some((k, val)) = part.trim().split_once('=') {
                out.entry(k.trim().to_owned()).or_insert_with(|| val.trim().trim_matches('"').to_owned());
            }
        }
    }
    out
}

// ---- EMSMDB request types -------------------------------------------------------------------------------

/// Connect request body (MS-OXCMAPIHTTP 2.2.4.1.1).
struct ConnectReq {
    user_dn: String,
    cpid: u32,
}

fn parse_connect(body: &[u8]) -> Result<ConnectReq, WireError> {
    let mut r = Reader::new(body);
    let user_dn = r.cstr_lossy()?;
    let _flags = r.u32()?;
    let cpid = r.u32()?;
    let _lcid_sort = r.u32()?;
    let _lcid_string = r.u32()?;
    let aux_buf = nspi::read_aux(&mut r)?;
    // Auxiliary data (client performance/capability blocks) is informational only.
    tracing::debug!(blocks = aux::parse_lenient(aux_buf).len(), "Connect auxiliary buffer");
    Ok(ConnectReq { user_dn, cpid })
}

/// Writes the auxiliary buffer (size + bytes) that ends a response.
fn write_aux(w: &mut Writer, blocks: &[u8]) {
    let buf = aux::wrap_output(blocks);
    w.u32(buf.len() as u32).bytes(&buf);
}

/// `RpcErrorCode.ProtocolDisabled`.
const PROTOCOL_DISABLED: u32 = 0x7D8;

fn connect_failure(error: u32, hostname: &str) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(0).u32(error).u32(0).u32(0).u32(0).cstr("").utf16z("");
    write_aux(&mut w, &aux::server_info_blocks(hostname));
    w.into_vec()
}

fn connect(state: &AppState, _ctx: &Ctx, account: &Account, cookies: &HashMap<String, String>, body: &[u8], mapi: bool) -> HandlerResult {
    let req = parse_connect(body).map_err(|_| code::INVALID_REQUEST_BODY)?;
    let identity = crate::ids::MailboxIdentity::new(account.id, &account.primary_address, &account.display_name, &state.config.hostname);
    if !req.user_dn.is_empty() && !nspi::dn_is_ours(&req.user_dn, &identity) {
        return Ok(plain_reply(connect_failure(crate::props::ec::UNKNOWN_USER, &state.config.hostname)));
    }
    if !mapi {
        return Ok(plain_reply(connect_failure(PROTOCOL_DISABLED, &state.config.hostname)));
    }
    // A reconnect replaces the old session (MS-OXCMAPIHTTP 3.2.5.6).
    if let Some(old) = cookies.get(COOKIE_CONTEXT)
        && SESSIONS.lookup(old, Endpoint::Emsmdb, account.id).is_ok()
    {
        SESSIONS.destroy(old);
    }
    let cpid = if req.cpid == 0 { 1252 } else { req.cpid };
    let sess = SESSIONS.create(Endpoint::Emsmdb, account.id, EmsmdbSession::new(identity, cpid));
    let mut w = Writer::new();
    w.u32(0).u32(0);
    // PollsMax, RetryCount, RetryDelay.
    w.u32(60_000).u32(6).u32(10_000);
    // DnPrefix: Exchange (RpcDispatch.Connect) answers an empty one, so clients send recipients' legacy DNs whole.
    w.cstr("");
    w.utf16z(&account.display_name);
    // Server info blocks, then ExOrgInfo, ServerSessionInfo and ClientControl.
    let mut blocks = aux::server_info_blocks(&state.config.hostname);
    let connect_time = chrono::Local::now().format("%-m/%-d/%Y %-I:%M:%S %p").to_string();
    blocks.extend(aux::connect_success_blocks(&state.config.hostname, &connect_time, aux::next_connection_id()));
    write_aux(&mut w, &blocks);
    Ok(Reply { body: w.into_vec(), cookies: session_cookies(&sess) })
}

fn parse_disconnect(body: &[u8]) -> Result<(), WireError> {
    let mut r = Reader::new(body);
    nspi::read_aux(&mut r).map(|_| ())
}

fn disconnect_response() -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(0).u32(0);
    nspi::write_empty_aux(&mut w);
    w.into_vec()
}

fn parse_notification_wait(body: &[u8]) -> Result<(), WireError> {
    let mut r = Reader::new(body);
    r.u32()?;
    nspi::read_aux(&mut r).map(|_| ())
}

struct ExecuteReq {
    flags: u32,
    rop_buffer: Vec<u8>,
    max_out: u32,
}

fn parse_execute(body: &[u8]) -> Result<ExecuteReq, WireError> {
    let mut r = Reader::new(body);
    let flags = r.u32()?;
    let n = r.u32()? as usize;
    let rop_buffer = r.bytes(n)?.to_vec();
    let max_out = r.u32()?;
    let aux_buf = nspi::read_aux(&mut r)?;
    tracing::debug!(blocks = aux::parse_lenient(aux_buf).len(), "Execute auxiliary buffer");
    Ok(ExecuteReq { flags, rop_buffer, max_out })
}

fn execute_response(error: u32, rop_buffer: &[u8]) -> Vec<u8> {
    let mut w = Writer::new();
    w.u32(0).u32(error).u32(0).u32(rop_buffer.len() as u32).bytes(rop_buffer);
    nspi::write_empty_aux(&mut w);
    w.into_vec()
}

/// `EmsmdbConstants`: the size of an extended buffer header, the largest ROP buffer of one pass, the largest chained
/// response, and the least room left for which a FastTransfer pass is chained (`ExtendedBufferHeaderSize +
/// MaxRopBufferSize / 2`).
const EXT_HEADER: usize = 8;
const MAX_ROP_BUFFER: usize = 32767;
const ULTRA_MAX_CHAINED: usize = 1_048_576;
const MIN_FAST_TRANSFER_CHAIN: usize = EXT_HEADER + MAX_ROP_BUFFER / 2;

/// Runs the ROPs of an Execute request and builds the response body.
/// Runs an Execute and logs its completion (debug): elapsed time since the request began, response size, the ROP ids.
async fn run_execute(sess: &Session, state: &AppState, req: ExecuteReq, started: Instant) -> (u32, Vec<u8>) {
    let mut ids: Vec<u8> = Vec::new();
    let out = run_execute_inner(sess, state, req, &mut ids).await;
    let rops = ids.iter().map(|i| format!("{i:02X}")).collect::<Vec<_>>().join(",");
    tracing::debug!(account_id = sess.account_id, ms = started.elapsed().as_millis() as u64, response_bytes = out.1.len(), response_code = out.0, rops = %rops, "MAPI Execute done");
    out
}

async fn run_execute_inner(sess: &Session, state: &AppState, req: ExecuteReq, ids: &mut Vec<u8>) -> (u32, Vec<u8>) {
    use crate::props::ec;
    let Ok(payloads) = ext::parse_chain(&req.rop_buffer) else {
        return (code::SUCCESS, execute_response(ec::RPC_FORMAT, &[]));
    };
    let Ok((rb, chained)) = ext::RopBuffer::parse_request(&payloads) else {
        return (code::SUCCESS, execute_response(ec::RPC_FORMAT, &[]));
    };
    let chain = req.flags & ext::EXEC_CHAIN != 0;
    let limit = if chain { ext::MAX_CHAIN * ext::MAX_PAYLOAD } else { ext::MAX_PAYLOAD };
    let budget = (req.max_out as usize).min(limit);
    // Leave room for RopSize and the handle table in the response.
    let rop_budget = budget.saturating_sub(2 + 4 * rb.handles.len()).min(0xFFF0);

    let mut em = sess.emsmdb.lock().await;
    let in_handles = rb.handles.clone();
    em.chained = chained;
    let ex = em.execute(state, &rb.rops, rb.handles, rop_budget, false).await;
    ids.extend_from_slice(&ex.rop_ids);
    let mut dumped = ex.rops.clone();
    let out = ext::RopBuffer { rops: ex.rops, handles: ex.handles.clone() }.encode();
    let payloads: Vec<Vec<u8>> = out.chunks(ext::MAX_PAYLOAD).map(<[u8]>::to_vec).collect();
    let mut handles = ex.handles;
    // With the Chain flag, a pass whose last ROP made a fake request
    // (RopDriver.CreateFakeRopRequest) is followed by further passes running that request, each its own ROP buffer
    // (at most MaxRopBufferSize, with the handle table) in its own extended buffer, while the response
    // (UltraMaxChainedExtendedRopBufferSize at most) has room for MinFastTransferChainSize more and fewer than
    // MaxChainBuffers buffers were written. A pass that does not make a fake request again ends the chain.
    let enc = ext::Encoding::for_client(req.flags);
    let mut fake = if chain && payloads.len() == 1 { ex.fake } else { None };
    if fake.is_none() {
        drop(em);
        dump_execute(&sess.id, &rb.rops, &in_handles, &dumped, &handles);
        return match ext::build_chain(&payloads, enc) {
            Ok(chain_bytes) => (code::SUCCESS, execute_response(ec::SUCCESS, &chain_bytes)),
            Err(_) => (code::SUCCESS, execute_response(ec::GENERAL_FAILURE, &[])),
        };
    }
    // Each pass is wrapped (compressed, obfuscated) as it is written; the room left counts the wrapped sizes.
    let Ok(first) = ext::build_chain(&payloads, enc) else { return (code::SUCCESS, execute_response(ec::GENERAL_FAILURE, &[])) };
    let total = (req.max_out as usize).min(ULTRA_MAX_CHAINED);
    let mut used = first.len();
    let mut parts = vec![first];
    while let Some(rops) = fake.take() {
        let left = total.saturating_sub(used);
        if parts.len() >= ext::MAX_CHAIN || left < MIN_FAST_TRANSFER_CHAIN {
            break;
        }
        let pass = (left - EXT_HEADER).min(MAX_ROP_BUFFER);
        let budget = pass.saturating_sub(2 + 4 * handles.len());
        let ex = em.execute(state, &rops, handles.clone(), budget, true).await;
        ids.extend_from_slice(&ex.rop_ids);
        if ex.rops.is_empty() {
            break;
        }
        dumped.extend_from_slice(&ex.rops);
        let buf = ext::RopBuffer { rops: ex.rops, handles: ex.handles.clone() }.encode();
        let Ok(part) = ext::build_chain(&[buf], enc) else { break };
        used += part.len();
        parts.push(part);
        handles = ex.handles;
        fake = ex.fake;
    }
    drop(em);
    dump_execute(&sess.id, &rb.rops, &in_handles, &dumped, &handles);
    let n = parts.len();
    for p in &mut parts[..n - 1] {
        ext::clear_last(p);
    }
    (code::SUCCESS, execute_response(ec::SUCCESS, &parts.concat()))
}

// ---- NSPI Bind --------------------------------------------------------------------------------------------

fn bind(state: &AppState, _ctx: &Ctx, account: &Account, cookies: &HashMap<String, String>, body: &[u8], mapi: bool) -> HandlerResult {
    nspi::parse_bind(body).map_err(|_| code::INVALID_REQUEST_BODY)?;
    if !mapi {
        return Ok(plain_reply(nspi::bind_refusal(&nspi::server_guid(&state.config.hostname))));
    }
    if let Some(old) = cookies.get(COOKIE_CONTEXT)
        && SESSIONS.lookup(old, Endpoint::Nspi, account.id).is_ok()
    {
        SESSIONS.destroy(old);
    }
    let identity = crate::ids::MailboxIdentity::new(account.id, &account.primary_address, &account.display_name, &state.config.hostname);
    let sess = SESSIONS.create(Endpoint::Nspi, account.id, EmsmdbSession::new(identity, 1252));
    Ok(Reply { body: nspi::bind_response(&nspi::server_guid(&state.config.hostname)), cookies: session_cookies(&sess) })
}

// ---- response building ----------------------------------------------------------------------------------

fn http_date(t: DateTime<Utc>) -> String {
    t.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn common_headers(ctx: &Ctx, response_code: u32) -> HeaderMap {
    let mut h = HeaderMap::new();
    let mut put = |name: &'static str, value: &str| {
        if let Ok(v) = HeaderValue::from_str(value) {
            h.insert(HeaderName::from_static(name), v);
        }
    };
    put("content-type", CONTENT_TYPE);
    put("x-requesttype", &ctx.request_type);
    put("x-requestid", &ctx.request_id);
    put("x-responsecode", &response_code.to_string());
    put("x-serverapplication", SERVER_APPLICATION);
    put("x-pendingperiod", &PENDING_PERIOD.as_millis().to_string());
    put("x-expirationinfo", &SESSION_TIMEOUT.as_millis().to_string());
    put("cache-control", "private");
    if let Some(ci) = &ctx.client_info {
        put("x-clientinfo", ci);
    }
    h
}

fn add_cookies(h: &mut HeaderMap, cookies: &[String]) {
    for c in cookies {
        if let Ok(v) = HeaderValue::from_str(c) {
            h.append(header::SET_COOKIE, v);
        }
    }
}

/// The meta-tag block that ends processing: `DONE`, the closing headers and the blank line.
fn done_block(ctx: &Ctx, response_code: u32) -> Vec<u8> {
    format!(
        "DONE\r\nX-ResponseCode: {response_code}\r\nX-ElapsedTime: {}\r\nX-StartTime: {}\r\n\r\n",
        ctx.started.elapsed().as_millis(),
        http_date(ctx.started_utc)
    )
    .into_bytes()
}

/// A complete (non-chunked) response for a finished request.
fn done(ctx: &Ctx, result: HandlerResult) -> Response {
    match result {
        Err(c) => failure(ctx, c),
        Ok(reply) => {
            let mut body = b"PROCESSING\r\n".to_vec();
            body.extend(done_block(ctx, code::SUCCESS));
            body.extend(reply.body);
            let mut h = common_headers(ctx, code::SUCCESS);
            add_cookies(&mut h, &reply.cookies);
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
            let mut resp = Response::new(Body::from(body));
            *resp.headers_mut() = h;
            resp
        }
    }
}

/// A header-level failure: `200 OK`, `X-ResponseCode` set, empty body.
fn failure(ctx: &Ctx, response_code: u32) -> Response {
    let mut h = common_headers(ctx, response_code);
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(0));
    let mut resp = Response::new(Body::empty());
    *resp.headers_mut() = h;
    resp
}

/// A failure before the request type or id is known.
fn plain_failure(status: StatusCode, request_type: &str, request_id: &str, response_code: u32) -> Response {
    let ctx = Ctx {
        endpoint: Endpoint::Emsmdb,
        request_type: request_type.chars().take(64).collect(),
        request_id: request_id.chars().take(256).collect(),
        client_info: None,
        started: Instant::now(),
        started_utc: Utc::now(),
    };
    let mut r = failure(&ctx, response_code);
    *r.status_mut() = status;
    r
}

/// A chunked response: PROCESSING now, PENDING while `work` runs, then DONE and the body. The work keeps
/// running (and finishes its bookkeeping) even if the client goes away.
fn streaming<F>(ctx: &Ctx, cookies: &[String], work: F) -> Response
where
    F: Future<Output = (u32, Vec<u8>)> + Send + 'static,
{
    let mut h = common_headers(ctx, code::SUCCESS);
    add_cookies(&mut h, cookies);
    let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(8);
    let (started, started_utc) = (ctx.started, ctx.started_utc);
    let tail = Ctx {
        endpoint: ctx.endpoint,
        request_type: String::new(),
        request_id: String::new(),
        client_info: None,
        started,
        started_utc,
    };
    tokio::spawn(async move {
        let _ = tx.send(Bytes::from_static(b"PROCESSING\r\n")).await;
        tokio::pin!(work);
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + PENDING_PERIOD, PENDING_PERIOD);
        let (response_code, body) = loop {
            tokio::select! {
                r = &mut work => break r,
                _ = tick.tick() => {
                    if tx.send(Bytes::from_static(b"PENDING\r\n")).await.is_err() {
                        // The client left; still wait for the work so sequencing state is released.
                        break work.await;
                    }
                }
            }
        };
        let mut out = done_block(&tail, response_code);
        out.extend(body);
        let _ = tx.send(Bytes::from(out)).await;
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, Infallible>(b), rx)) });
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.headers_mut() = h;
    resp
}

/// The page served for `GET` (a human-readable liveness check, like Exchange's own).
fn status_page(endpoint: Endpoint, state: &AppState) -> Response {
    let html = format!(
        "<!DOCTYPE html><html><head><title>MAPI over HTTP</title></head><body><h1>MAPI over HTTP</h1>\
         <p>Endpoint: {}</p><p>Server: {}</p><p>Application: {SERVER_APPLICATION}</p>\
         <p>Active sessions: {}</p></body></html>",
        endpoint.path(),
        state.config.hostname.replace(['<', '>', '&'], ""),
        SESSIONS.len()
    );
    let mut resp = html.into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    resp
}

/// Diagnostics: with the environment variable `EXMAIL_MAPI_DUMP` naming a directory, every Execute's ROP request and
/// response buffers (and handle tables) are appended there as hex, one file per session. Off unless set; the dump
/// holds mailbox content, so it is for debugging a client only.
fn dump_execute(session: &str, req: &[u8], req_handles: &[u32], resp: &[u8], resp_handles: &[u32]) {
    use std::io::Write as _;
    let Some(dir) = std::env::var_os("EXMAIL_MAPI_DUMP") else { return };
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let name: String = session.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(64).collect();
    let path = std::path::Path::new(&dir).join(format!("{name}.txt"));
    let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else { return };
    let _ = writeln!(f, "{} REQ {} H {:?}", Utc::now().format("%H:%M:%S%.3f"), hex(req), req_handles);
    let _ = writeln!(f, "{} RSP {} H {:?}", Utc::now().format("%H:%M:%S%.3f"), hex(resp), resp_handles);
}
